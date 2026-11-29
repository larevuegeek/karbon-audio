//! AMR-NB : transmission discontinue. Entre deux trames SID (spectre et énergie du bruit de
//! fond), le décodeur synthétise un bruit de confort : spectre et énergie interpolés, LSF
//! légèrement variées, excitation pseudo-aléatoire. Hors silence, il tient l'historique
//! des LSF et de l'énergie qui servira au premier bruit de confort.

use super::amr_nb_codebook::L_SUBFR;
use super::amr_nb_enhance::CbGainAverage;
use super::amr_nb_filters::{lsf_lsp, lsp_az, lsp_lsf, reorder_lsf, syn_filt, L_FRAME, M, MP1};
use super::amr_nb_gain::GcPred;
use super::amr_nb_lsf::LsfDecoder;
use super::amr_nb_tables::{DTX_LOG_EN_ADJUST, LSF_HIST_MEAN_SCALE};
use super::amr_ops::{
    abs_s, add, div_s, l_add, l_mac, l_msu, l_mult, l_shl, l_shr, l_shr_r, l_sub, log2, mult, norm_l, pow2, round, shl, shr, sub, MAX_16,
    MAX_32, MIN_16,
};
use super::{Mode, RxFrame};

const DTX_HIST_SIZE: usize = 8;
const DTX_MAX_EMPTY_THRESH: i16 = 50;
const DTX_ELAPSED_FRAMES_THRESH: i16 = 24 + 7 - 1;
const DTX_HANG_CONST: i16 = 7;
const PN_INITIAL_SEED: i32 = 0x7081_6958;
const LSF_GAP: i16 = 205;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DtxState {
    Speech,
    Dtx,
    DtxMute,
}

/// Registre pseudo-aléatoire du bruit de confort : `bits` bits.
pub(super) fn pseudonoise(register: &mut i32, bits: u32) -> i16 {
    let mut noise: i16 = 0;
    for _ in 0..bits {
        let sn = (*register & 1) ^ i32::from(*register & 0x1000_0000 != 0);
        noise = (noise << 1) | (*register & 1) as i16;
        *register >>= 1;
        if sn & 1 != 0 {
            *register |= 0x4000_0000;
        }
    }
    noise
}

/// Innovation de bruit : 10 impulsions de ±4 096 à des positions tirées au hasard.
fn build_cn_code(seed: &mut i32, cod: &mut [i16; L_SUBFR]) {
    cod.fill(0);
    for k in 0..10 {
        let i = pseudonoise(seed, 2);
        let i = add((l_mult(i, 10) as i16) >> 1, k);
        let sign = pseudonoise(seed, 1);
        cod[i as usize] = if sign > 0 { 4096 } else { -4096 };
    }
}

/// Coefficients de prédiction → coefficients de réflexion (0 si le filtre est instable).
fn a_refl(a: &[i16], refl: &mut [i16; M]) {
    let mut a_state = [0i16; M];
    let mut b_state = [0i16; M];
    a_state.copy_from_slice(&a[..M]);
    for i in (0..M).rev() {
        if abs_s(a_state[i]) >= 4096 {
            refl.fill(0);
            break;
        }
        refl[i] = shl(a_state[i], 3);
        let acc = l_sub(MAX_32, l_mult(refl[i], refl[i]));
        let norm_shift = norm_l(acc);
        let scale = 15 - norm_shift;
        let norm_prod = round(l_shl(acc, norm_shift));
        let factor = div_s(16384, norm_prod);
        for j in 0..i {
            let acc = l_msu(i32::from(a_state[j]) << 16, refl[i], a_state[i - j - 1]);
            let temp = round(acc);
            let value = l_shr_r(l_mult(factor, temp), scale);
            let absolute = value.wrapping_sub(i32::from(value < 0));
            if absolute ^ (absolute >> 31) > 32767 {
                refl.fill(0);
                break;
            }
            b_state[j] = value as i16;
        }
        a_state[..i].copy_from_slice(&b_state[..i]);
    }
}

pub(super) struct DtxDecoder {
    since_last_sid: i16,
    true_sid_period_inv: i16,
    log_en: i16,
    old_log_en: i16,
    pn_seed: i32,
    lsp: [i16; M],
    lsp_old: [i16; M],
    lsf_hist: [i16; M * DTX_HIST_SIZE],
    lsf_hist_ptr: usize,
    lsf_hist_mean: [i16; M * DTX_HIST_SIZE],
    log_pg_mean: i16,
    log_en_hist: [i16; DTX_HIST_SIZE],
    log_en_hist_ptr: usize,
    log_en_adjust: i16,
    hangover_count: i16,
    elapsed_count: i16,
    sid_frame: bool,
    valid_data: bool,
    hangover_added: bool,
    pub(super) global_state: DtxState,
    data_updated: bool,
}

const LSP_INIT: [i16; M] = [30000, 26000, 21000, 15000, 8000, 0, -8000, -15000, -21000, -26000];
const LSF_HIST_INIT: [i16; M] = [1384, 2077, 3420, 5108, 6742, 8122, 9863, 11092, 12714, 13701];

impl Default for DtxDecoder {
    fn default() -> Self {
        let mut lsf_hist = [0i16; M * DTX_HIST_SIZE];
        for chunk in lsf_hist.as_chunks_mut::<M>().0 {
            chunk.copy_from_slice(&LSF_HIST_INIT);
        }
        Self {
            since_last_sid: 0,
            true_sid_period_inv: 1 << 13,
            log_en: 3500,
            old_log_en: 3500,
            pn_seed: PN_INITIAL_SEED,
            lsp: LSP_INIT,
            lsp_old: LSP_INIT,
            lsf_hist,
            lsf_hist_ptr: 0,
            lsf_hist_mean: [0; M * DTX_HIST_SIZE],
            log_pg_mean: 0,
            log_en_hist: [3500; DTX_HIST_SIZE],
            log_en_hist_ptr: 0,
            log_en_adjust: 0,
            hangover_count: DTX_HANG_CONST,
            elapsed_count: 32767,
            sid_frame: false,
            valid_data: false,
            hangover_added: false,
            global_state: DtxState::Dtx,
            data_updated: false,
        }
    }
}

/// États du décodeur que le bruit de confort modifie.
pub(super) struct ComfortTargets<'a> {
    pub mem_syn: &'a mut [i16; M],
    pub lsf: &'a mut LsfDecoder,
    pub pred: &'a mut GcPred,
    pub cb_gain: &'a mut CbGainAverage,
}

impl DtxDecoder {
    /// Nouvel état de transmission d'après le type de la trame reçue.
    pub(super) fn rx_handler(&mut self, frame: RxFrame) -> DtxState {
        let sid = matches!(frame, RxFrame::SidFirst | RxFrame::SidUpdate | RxFrame::SidBad);
        let lost = matches!(frame, RxFrame::NoData | RxFrame::SpeechBad | RxFrame::Onset);
        let mut new_state;
        if sid || (matches!(self.global_state, DtxState::Dtx | DtxState::DtxMute) && lost) {
            new_state = DtxState::Dtx;
            if self.global_state == DtxState::DtxMute && matches!(frame, RxFrame::SidBad | RxFrame::SidFirst | RxFrame::Onset | RxFrame::NoData) {
                new_state = DtxState::DtxMute;
            }
            self.since_last_sid = self.since_last_sid.wrapping_add(1);
            if frame != RxFrame::SidUpdate && self.since_last_sid > DTX_MAX_EMPTY_THRESH {
                new_state = DtxState::DtxMute;
            }
        } else {
            new_state = DtxState::Speech;
            self.since_last_sid = 0;
        }
        if !self.data_updated && frame == RxFrame::SidUpdate {
            self.elapsed_count = 0;
        }
        self.elapsed_count = add(self.elapsed_count, 1);
        self.hangover_added = false;
        let enc_state = if sid || matches!(frame, RxFrame::Onset | RxFrame::NoData) {
            if frame == RxFrame::NoData && new_state == DtxState::Speech { DtxState::Speech } else { DtxState::Dtx }
        } else {
            DtxState::Speech
        };
        if enc_state == DtxState::Speech {
            self.hangover_count = DTX_HANG_CONST;
        } else if self.elapsed_count > DTX_ELAPSED_FRAMES_THRESH {
            self.hangover_added = true;
            self.elapsed_count = 0;
            self.hangover_count = 0;
        } else if self.hangover_count == 0 {
            self.elapsed_count = 0;
        } else {
            self.hangover_count -= 1;
        }
        if new_state != DtxState::Speech {
            self.sid_frame = false;
            self.valid_data = false;
            match frame {
                RxFrame::SidFirst => self.sid_frame = true,
                RxFrame::SidUpdate => {
                    self.sid_frame = true;
                    self.valid_data = true;
                }
                RxFrame::SidBad => {
                    self.sid_frame = true;
                    self.hangover_added = false;
                }
                _ => {}
            }
        }
        new_state
    }

    /// Bruit de confort d'une trame : `synth` et les LPC des 4 sous-trames dans `a_t`.
    pub(super) fn decode(&mut self, targets: ComfortTargets, new_state: DtxState, mode: Mode, parm: &[i16], synth: &mut [i16; L_FRAME], a_t: &mut [i16; 4 * MP1]) {
        let mode_index = mode as usize;
        if self.hangover_added && self.sid_frame {
            self.average_history(mode_index);
        }
        if self.sid_frame {
            self.lsp_old = self.lsp;
            self.old_log_en = self.log_en;
            if self.valid_data {
                let length = self.since_last_sid.min(32);
                self.since_last_sid = 0;
                let shifted = i32::from(length) << 10;
                let temp = if shifted != i32::from(shifted as i16) { if length > 0 { MAX_16 } else { MIN_16 } } else { shifted as i16 };
                self.true_sid_period_inv = if length >= 2 { div_s(1 << 10, temp) } else { 1 << 14 };
                targets.lsf.init_past_rq(parm[0]);
                targets.lsf.decode_3(Mode::MrDtx, false, &parm[1..4], &mut self.lsp);
                targets.lsf.clear_past_rq();
                let index = parm[4];
                self.log_en = if !(-64..=63).contains(&index) { if index > 0 { MAX_16 } else { MIN_16 } } else { index << 9 };
                self.log_en = self.log_en.wrapping_sub(2560 * 2);
                if index == 0 {
                    self.log_en = MIN_16;
                }
                if !self.data_updated || self.global_state == DtxState::Speech {
                    self.lsp_old = self.lsp;
                    self.old_log_en = self.log_en;
                }
            }
            let ma_pred_init = ((self.log_en >> 1).wrapping_sub(9000)).clamp(-14436, 0);
            let mr122 = ((i32::from(ma_pred_init) * 5443) >> 15) as i16;
            targets.pred.set_energies(ma_pred_init, mr122);
        }
        let adjust = DTX_LOG_EN_ADJUST[mode_index];
        let temp = if adjust > 1023 {
            MAX_16
        } else if adjust < -1024 {
            MIN_16
        } else {
            (((i32::from(adjust) << 5) * 3277) >> 15) as i16
        };
        let temp = temp >> 5;
        self.log_en_adjust = add(((i32::from(self.log_en_adjust) * 29491) >> 15) as i16, temp);

        let int_fac = mult(shl(self.since_last_sid.wrapping_add(1), 10), self.true_sid_period_inv);
        let int_fac = if int_fac > 1024 {
            16384
        } else if int_fac < -2048 {
            MIN_16
        } else {
            int_fac << 4
        };
        let mut log_en_int = l_mult(int_fac, self.log_en);
        let mut lsp_int = [0i16; M];
        for i in 0..M {
            lsp_int[i] = mult(int_fac, self.lsp[i]);
        }
        let int_fac = 16384i16.wrapping_sub(int_fac);
        log_en_int = l_mac(log_en_int, int_fac, self.old_log_en);
        for i in 0..M {
            let value = add(lsp_int[i], mult(int_fac, self.lsp_old[i]));
            let doubled = i32::from(value) << 1;
            lsp_int[i] = if doubled != i32::from(doubled as i16) { if value > 0 { MAX_16 } else { MIN_16 } } else { doubled as i16 };
        }

        let factor = self.log_pg_mean.wrapping_sub(2457);
        let factor = 4096i16.wrapping_sub(mult(factor, 9830));
        let variab_factor = if factor > 4095 {
            MAX_16
        } else if factor < 0 {
            0
        } else {
            factor << 3
        };
        let variab_index = pseudonoise(&mut self.pn_seed, 3) as usize;
        let mut lsf_int = [0i16; M];
        lsp_lsf(&lsp_int, &mut lsf_int);
        let mut lsf_int_variab = lsf_int;
        for i in 0..M {
            lsf_int_variab[i] = add(lsf_int_variab[i], mult(variab_factor, self.lsf_hist_mean[i + variab_index * M]));
        }
        reorder_lsf(&mut lsf_int, LSF_GAP);
        reorder_lsf(&mut lsf_int_variab, LSF_GAP);
        targets.lsf.past_lsf_q = lsf_int;
        let mut lsp_int_variab = [0i16; M];
        lsf_lsp(&lsf_int, &mut lsp_int);
        lsf_lsp(&lsf_int_variab, &mut lsp_int_variab);
        let mut acoeff = [0i16; MP1];
        let mut acoeff_variab = [0i16; MP1];
        lsp_az(&lsp_int, &mut acoeff);
        lsp_az(&lsp_int_variab, &mut acoeff_variab);
        for chunk in a_t.as_chunks_mut::<MP1>().0 {
            chunk.copy_from_slice(&acoeff);
        }
        let mut refl = [0i16; M];
        a_refl(&acoeff[1..], &mut refl);
        let mut pred_err = MAX_16;
        for &value in &refl {
            let square = (i32::from(value) * i32::from(value)) >> 15;
            let temp = if square <= 0x7FFF { MAX_16 - square as i16 } else { 0 };
            pred_err = mult(pred_err, temp);
        }
        let (log_pg_e, log_pg_m) = log2(i32::from(pred_err));
        let log_pg = shl(log_pg_e - 15, 12);
        let log_pg = shr(sub(0, add(log_pg, shr(log_pg_m, 15 - 12))), 1);
        self.log_pg_mean = add(mult(29491, self.log_pg_mean), mult(3277, log_pg));

        let log_en_int = l_shr(log_en_int, 10);
        let log_en_int = l_add(log_en_int, 4 * 65536);
        let log_en_int = l_sub(log_en_int, l_shl(i32::from(log_pg), 4));
        let log_en_int = l_add(log_en_int, l_shl(i32::from(self.log_en_adjust), 5));
        let exponent = (log_en_int >> 16) as i16;
        let mantissa = l_shr(l_sub(log_en_int, i32::from(exponent) << 16), 1) as i16;
        let level = pow2(exponent, mantissa) as i16;
        let mut ex = [0i16; L_SUBFR];
        for sub_index in 0..4 {
            build_cn_code(&mut self.pn_seed, &mut ex);
            for value in ex.iter_mut() {
                *value = mult(level, *value);
            }
            syn_filt(&acoeff_variab, Some(&ex), &mut synth[sub_index * L_SUBFR..(sub_index + 1) * L_SUBFR], targets.mem_syn, true);
        }
        targets.cb_gain.hang_var = 20;
        targets.cb_gain.hang_count = 0;

        if new_state == DtxState::DtxMute {
            let mut length = self.since_last_sid;
            if length > 32 {
                length = 32;
            } else if length <= 0 {
                length = 8;
            }
            let shifted = i32::from(length) << 10;
            let temp = if shifted != i32::from(shifted as i16) { if length > 0 { MAX_16 } else { MIN_16 } } else { shifted as i16 };
            self.true_sid_period_inv = div_s(1 << 10, temp);
            self.since_last_sid = 0;
            self.lsp_old = self.lsp;
            self.old_log_en = self.log_en;
            self.log_en = self.log_en.wrapping_sub(256).max(0);
        }
        if self.sid_frame && (self.valid_data || self.hangover_added) {
            self.since_last_sid = 0;
            self.data_updated = true;
        }
    }

    /// Fin de la période de maintien : moyennes des LSF et de l'énergie des dernières trames,
    /// et écarts de chaque trame à la moyenne (variation du bruit de confort).
    fn average_history(&mut self, mode_index: usize) {
        self.log_en_adjust = DTX_LOG_EN_ADJUST[mode_index];
        let mut ptr = self.lsf_hist_ptr + M;
        if ptr == M * DTX_HIST_SIZE {
            ptr = 0;
        }
        self.lsf_hist.copy_within(self.lsf_hist_ptr..self.lsf_hist_ptr + M, ptr);
        let mut ptr = self.log_en_hist_ptr + 1;
        if ptr == DTX_HIST_SIZE {
            ptr = 0;
        }
        self.log_en_hist[ptr] = self.log_en_hist[self.log_en_hist_ptr];
        self.log_en = 0;
        let mut sums = [0i32; M];
        for i in (0..DTX_HIST_SIZE).rev() {
            self.log_en = add(self.log_en, self.log_en_hist[i] >> 3);
            for j in (0..M).rev() {
                sums[j] = l_add(sums[j], i32::from(self.lsf_hist[i * M + j]));
            }
        }
        let mut lsf = [0i16; M];
        for j in 0..M {
            lsf[j] = (sums[j] >> 3) as i16;
        }
        lsf_lsp(&lsf, &mut self.lsp);
        self.log_en = sub(self.log_en, self.log_en_adjust);
        self.lsf_hist_mean = self.lsf_hist;
        for i in (0..M).rev() {
            let mut sum = 0i32;
            for j in (0..8).rev() {
                sum = l_add(sum, i32::from(self.lsf_hist_mean[i + j * M]));
            }
            let mean = (sum >> 3) as i16;
            for j in (0..8).rev() {
                let entry = &mut self.lsf_hist_mean[i + j * M];
                *entry = mult(sub(*entry, mean), LSF_HIST_MEAN_SCALE[i]);
                let negative = *entry < 0;
                *entry = abs_s(*entry);
                if *entry > 655 {
                    *entry = 655 + ((*entry - 655) >> 2);
                }
                if *entry > 1310 {
                    *entry = 1310;
                }
                if negative {
                    *entry = -*entry;
                }
            }
        }
    }

    /// Historique hors silence : LSF quantifiées et énergie de la trame synthétisée.
    pub(super) fn activity_update(&mut self, lsf: &[i16; M], frame: &[i16; L_FRAME]) {
        self.lsf_hist_ptr += M;
        if self.lsf_hist_ptr == M * DTX_HIST_SIZE {
            self.lsf_hist_ptr = 0;
        }
        self.lsf_hist[self.lsf_hist_ptr..self.lsf_hist_ptr + M].copy_from_slice(lsf);
        let mut energy = 0i32;
        for &value in frame.iter().rev() {
            let product = i32::from(value) * i32::from(value);
            energy = l_add(energy, if product != 0x4000_0000 { product << 1 } else { MAX_32 });
        }
        let (log_en_e, log_en_m) = log2(energy);
        let shifted = i32::from(log_en_e) << 10;
        let log_en_e = if shifted != i32::from(shifted as i16) { if log_en_e > 0 { MAX_16 } else { MIN_16 } } else { shifted as i16 };
        let log_en = log_en_e.wrapping_add(log_en_m >> 5).wrapping_sub(7497 + 1024);
        self.log_en_hist_ptr += 1;
        if self.log_en_hist_ptr == DTX_HIST_SIZE {
            self.log_en_hist_ptr = 0;
        }
        self.log_en_hist[self.log_en_hist_ptr] = log_en;
    }
}
