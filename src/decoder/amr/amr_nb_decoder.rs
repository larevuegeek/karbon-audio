//! Décodeur AMR-NB (3GPP TS 26.073) : 8 débits de 4,75 à 12,2 kbit/s et bruit de confort,
//! trames de 160 échantillons à 8 kHz. Portage du décodeur en virgule fixe d'opencore-amr
//! (`Decoder_amr`, `Speech_Decode_Frame`), sorties 16 bits ramenées à 13 bits comme lui.

use super::amr_nb_codebook::{
    dec_10i40_35bits, dec_8i40_31bits, dec_lag3, dec_lag6, decode_2i40_11bits, decode_2i40_9bits, decode_3i40_14bits, decode_4i40_17bits,
    pred_lt_3or6, L_SUBFR,
};
use super::amr_nb_dtx::{ComfortTargets, DtxDecoder, DtxState};
use super::amr_nb_enhance::{ex_ctrl, int_lsf, lsp_avg, BackgroundDetector, CbGainAverage, PhaseDispersion, Reception};
use super::amr_nb_filters::{agc2, int_lpc_1and3, int_lpc_1to3, lsf_lsp, syn_filt, PostFilter, PostProcess, L_FRAME, M, MP1};
use super::amr_nb_gain::{d_gain_code, d_gain_pitch, dec_gain, EcGainCode, EcGainPitch, GcPred};
use super::amr_nb_lsf::LsfDecoder;
use super::amr_nb_tables::{
    BITNO_MR102, BITNO_MR122, BITNO_MR475, BITNO_MR515, BITNO_MR59, BITNO_MR67, BITNO_MR74, BITNO_MR795, BITNO_MRDTX, MEAN_LSF_5,
    REORDERBITS_MR102, REORDERBITS_MR122, REORDERBITS_MR475, REORDERBITS_MR515, REORDERBITS_MR59, REORDERBITS_MR67, REORDERBITS_MR74,
    REORDERBITS_MR795, WINDOW_200_40,
};
use super::amr_ops::{add, l_add, l_mac, l_mult, l_shl, l_shr, mult, round, shl, sqrt_l_exp, MAX_16, MIN_16};

/// Débits, dans l'ordre du flux (et des tables).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Mode {
    Mr475,
    Mr515,
    Mr59,
    Mr67,
    Mr74,
    Mr795,
    Mr102,
    Mr122,
    MrDtx,
}

impl Mode {
    pub(super) fn from_index(index: u8) -> Self {
        [Self::Mr475, Self::Mr515, Self::Mr59, Self::Mr67, Self::Mr74, Self::Mr795, Self::Mr102, Self::Mr122, Self::MrDtx][usize::from(index.min(8))]
    }

    fn bit_sizes(self) -> &'static [i16] {
        match self {
            Self::Mr475 => &BITNO_MR475,
            Self::Mr515 => &BITNO_MR515,
            Self::Mr59 => &BITNO_MR59,
            Self::Mr67 => &BITNO_MR67,
            Self::Mr74 => &BITNO_MR74,
            Self::Mr795 => &BITNO_MR795,
            Self::Mr102 => &BITNO_MR102,
            Self::Mr122 => &BITNO_MR122,
            Self::MrDtx => &BITNO_MRDTX,
        }
    }

    /// Position, dans l'ordre des paramètres, de chaque bit transmis (ordre d'importance).
    fn reorder(self) -> &'static [i16] {
        match self {
            Self::Mr475 => &REORDERBITS_MR475,
            Self::Mr515 => &REORDERBITS_MR515,
            Self::Mr59 => &REORDERBITS_MR59,
            Self::Mr67 => &REORDERBITS_MR67,
            Self::Mr74 => &REORDERBITS_MR74,
            Self::Mr795 => &REORDERBITS_MR795,
            Self::Mr102 => &REORDERBITS_MR102,
            Self::Mr122 | Self::MrDtx => &REORDERBITS_MR122,
        }
    }
}

/// Type de trame reçue ; les trames abîmées ne viennent pas du format de stockage, mais d'un
/// transport qui les signale (RTP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum RxFrame {
    SpeechGood,
    SpeechDegraded,
    Onset,
    SpeechBad,
    SidFirst,
    SidUpdate,
    SidBad,
    NoData,
}

/// Bits utiles d'une trame SID.
const SID_BITS: usize = 39;
const MAX_SERIAL_SIZE: usize = 244;
const MAX_PRM_SIZE: usize = 57;
const PIT_MIN: i16 = 20;
const PIT_MIN_MR122: i16 = 18;
const PIT_MAX: i16 = 143;
const L_INTERPOL: usize = 11;
/// Historique d'excitation : hauteur maximale et marge d'interpolation.
const EXC: usize = PIT_MAX as usize + L_INTERPOL;
const SHARPMAX: i16 = 13017;

/// Octets de données (sans l'octet d'en-tête) d'une trame de type `frame_type` au format
/// de stockage (RFC 4867) ; les types réservés et les autres SID n'ont pas de données.
pub(crate) fn amr_nb_frame_bytes(frame_type: u8) -> usize {
    match frame_type {
        0..=7 => Mode::from_index(frame_type).reorder().len().div_ceil(8),
        8 => SID_BITS.div_ceil(8),
        _ => 0,
    }
}

pub(crate) struct AmrNbDecoder {
    old_exc: [i16; EXC + L_SUBFR],
    mem_syn: [i16; M],
    sharp: i16,
    old_t0: i16,
    lsp_old: [i16; M],
    prev_bf: bool,
    prev_pdf: bool,
    state: usize,
    t0_lag_buff: i16,
    in_background_noise: bool,
    voiced_hangover: i16,
    exc_energy_hist: [i16; 9],
    ltp_gain_history: [i16; 9],
    cb_gain: CbGainAverage,
    lsp_mean_save: [i16; M],
    lsf: LsfDecoder,
    ec_gain_p: EcGainPitch,
    ec_gain_c: EcGainCode,
    pred: GcPred,
    background: BackgroundDetector,
    nodata_seed: i16,
    ph_disp: PhaseDispersion,
    dtx: DtxDecoder,
    post_filter: PostFilter,
    post_process: PostProcess,
    prev_mode: Mode,
}

const LSP_INIT: [i16; M] = [30000, 26000, 21000, 15000, 8000, 0, -8000, -15000, -21000, -26000];

impl Default for AmrNbDecoder {
    fn default() -> Self {
        Self {
            old_exc: [0; EXC + L_SUBFR],
            mem_syn: [0; M],
            sharp: 0,
            old_t0: 40,
            lsp_old: LSP_INIT,
            prev_bf: false,
            prev_pdf: false,
            state: 0,
            t0_lag_buff: 40,
            in_background_noise: false,
            voiced_hangover: 0,
            exc_energy_hist: [0; 9],
            ltp_gain_history: [0; 9],
            cb_gain: CbGainAverage::default(),
            lsp_mean_save: MEAN_LSF_5,
            lsf: LsfDecoder::default(),
            ec_gain_p: EcGainPitch::default(),
            ec_gain_c: EcGainCode::default(),
            pred: GcPred::default(),
            background: BackgroundDetector::default(),
            nodata_seed: 21845,
            ph_disp: PhaseDispersion::default(),
            dtx: DtxDecoder::default(),
            post_filter: PostFilter::default(),
            post_process: PostProcess::default(),
            prev_mode: Mode::Mr475,
        }
    }
}

impl AmrNbDecoder {
    /// Décode une trame au format de stockage : `header` (type dans les bits 3 à 6) et ses
    /// données ; 160 échantillons dans `out`.
    pub(crate) fn decode_frame(&mut self, header: u8, data: &[u8], out: &mut [i16; L_FRAME]) {
        let frame_type = (header >> 3) & 0x0F;
        let mut serial = [0i16; MAX_SERIAL_SIZE];
        let bit = |index: usize| data.get(index >> 3).map_or(0, |&byte| i16::from((byte >> (7 - (index & 7))) & 1));
        let (mode, rx) = match frame_type {
            0..=7 => {
                let mode = Mode::from_index(frame_type);
                for (index, &position) in mode.reorder().iter().enumerate() {
                    serial[position as usize] = bit(index);
                }
                (mode, RxFrame::SpeechGood)
            }
            8 => {
                for (index, value) in serial.iter_mut().enumerate().take(SID_BITS) {
                    *value = bit(index);
                }
                let mode = (0..3).fold(0u8, |mode, i| mode | ((serial[36 + i] as u8) << i));
                (Mode::from_index(mode), if serial[35] == 0 { RxFrame::SidFirst } else { RxFrame::SidUpdate })
            }
            // Autres trames SID (GSM-EFR, IS-641, PDC) et types réservés : trame absente.
            _ => (self.prev_mode, RxFrame::NoData),
        };
        self.decode(mode, &serial, rx, out);
        self.prev_mode = mode;
    }

    /// `Speech_Decode_Frame` : paramètres, décodage, post-filtre et passe-haut.
    fn decode(&mut self, mode: Mode, serial: &[i16; MAX_SERIAL_SIZE], rx: RxFrame, synth: &mut [i16; L_FRAME]) {
        let mut parm = [0i16; MAX_PRM_SIZE + 1];
        let sizes = if matches!(rx, RxFrame::SidBad | RxFrame::SidUpdate) { Mode::MrDtx.bit_sizes() } else { mode.bit_sizes() };
        let mut position = 0;
        for (value, &size) in parm.iter_mut().zip(sizes) {
            *value = serial[position..position + size as usize].iter().fold(0, |value, &bit| (value << 1) | bit);
            position += size as usize;
        }
        let mut a_t = [0i16; 4 * MP1];
        self.decode_parameters(mode, &mut parm, rx, synth, &mut a_t);
        self.post_filter.filter(mode, synth, &a_t);
        self.post_process.process(synth);
        for value in synth.iter_mut() {
            *value &= !7;
        }
    }

    /// Remise à zéro partielle à l'entrée d'une période de silence.
    fn reset_for_dtx(&mut self) {
        self.old_exc[..EXC].fill(0);
        self.sharp = 0;
        self.old_t0 = 40;
        self.prev_bf = false;
        self.prev_pdf = false;
        self.state = 0;
        self.t0_lag_buff = 40;
        self.in_background_noise = false;
        self.voiced_hangover = 0;
        self.ltp_gain_history = [0; 9];
        self.cb_gain = CbGainAverage::default();
        self.lsf = LsfDecoder::default();
        self.ec_gain_p = EcGainPitch::default();
        self.ec_gain_c = EcGainCode::default();
        self.background = BackgroundDetector::default();
        self.nodata_seed = 21845;
        self.ph_disp = PhaseDispersion::default();
    }

    /// Paramètres aléatoires d'une trame absente hors silence.
    fn build_cn_param(&mut self, mode: Mode, parm: &mut [i16]) {
        let seed = l_mult(self.nodata_seed, 31821) >> 1;
        self.nodata_seed = l_add(seed, 13849) as i16;
        let start = (self.nodata_seed & 0x7F) as usize;
        for (index, &size) in mode.bit_sizes().iter().enumerate() {
            let mask = !(0xFFFFi32 << size) as i16;
            parm[index] = WINDOW_200_40[start + index] & mask;
        }
    }

    /// `Decoder_amr`.
    fn decode_parameters(&mut self, mode: Mode, parm: &mut [i16], rx: RxFrame, synth: &mut [i16; L_FRAME], a_t: &mut [i16; 4 * MP1]) {
        let new_state = self.dtx.rx_handler(rx);
        if new_state != DtxState::Speech {
            self.reset_for_dtx();
            let targets = ComfortTargets { mem_syn: &mut self.mem_syn, lsf: &mut self.lsf, pred: &mut self.pred, cb_gain: &mut self.cb_gain };
            self.dtx.decode(targets, new_state, mode, parm, synth, a_t);
            lsf_lsp(&self.lsf.past_lsf_q, &mut self.lsp_old);
            lsp_avg(&mut self.lsp_mean_save, &self.lsf.past_lsf_q);
            self.dtx.global_state = new_state;
            return;
        }

        let mut bfi = false;
        let mut pdfi = false;
        match rx {
            RxFrame::SpeechBad | RxFrame::NoData | RxFrame::Onset => {
                bfi = true;
                if matches!(rx, RxFrame::NoData | RxFrame::Onset) {
                    self.build_cn_param(mode, parm);
                }
            }
            RxFrame::SpeechDegraded => pdfi = true,
            _ => {}
        }
        if bfi {
            self.state += 1;
        } else if self.state == 6 {
            self.state = 5;
        } else {
            self.state = 0;
        }
        self.state = self.state.min(6);
        match self.dtx.global_state {
            DtxState::Dtx => {
                self.state = 5;
                self.prev_bf = false;
            }
            DtxState::DtxMute => {
                self.state = 5;
                self.prev_bf = true;
            }
            DtxState::Speech => {}
        }

        let prev_lsf = self.lsf.past_lsf_q;
        let mut lsp_new = [0i16; M];
        let mut cursor;
        if mode != Mode::Mr122 {
            self.lsf.decode_3(mode, bfi, &parm[..3], &mut lsp_new);
            cursor = 3;
            int_lpc_1to3(&self.lsp_old, &lsp_new, a_t);
        } else {
            let mut lsp_mid = [0i16; M];
            self.lsf.decode_5(bfi, &parm[..5], &mut lsp_mid, &mut lsp_new);
            cursor = 5;
            int_lpc_1and3(&self.lsp_old, &lsp_mid, &lsp_new, a_t);
        }
        self.lsp_old = lsp_new;

        let low_rate = matches!(mode, Mode::Mr475 | Mode::Mr515 | Mode::Mr59);
        let mut even_subframe = false;
        let mut index_mr475 = 0;
        let mut t0: i16 = 0;
        let mut code = [0i16; L_SUBFR];
        let mut excp = [0i16; L_SUBFR];
        for subframe_number in 0..4usize {
            let i_subfr = subframe_number * L_SUBFR;
            even_subframe = !even_subframe;
            let mut pit_flag = i_subfr as i16;
            if i_subfr == L_FRAME / 2 && !matches!(mode, Mode::Mr475 | Mode::Mr515) {
                pit_flag = 0;
            }
            macro_rules! next {
                () => {{
                    let value = parm[cursor];
                    cursor += 1;
                    value
                }};
            }
            let index = next!();
            let mut t0_frac;
            if mode != Mode::Mr122 {
                let flag4 = matches!(mode, Mode::Mr475 | Mode::Mr515 | Mode::Mr59 | Mode::Mr67);
                let (low, range) = if mode == Mode::Mr795 { (10, 19) } else { (5, 9) };
                let mut t0_min = (self.old_t0 - low).max(PIT_MIN);
                let mut t0_max = t0_min + range;
                if t0_max > PIT_MAX {
                    t0_max = PIT_MAX;
                    t0_min = t0_max - range;
                }
                (t0, t0_frac) = dec_lag3(index, t0_min, t0_max, pit_flag, self.old_t0, flag4);
                self.t0_lag_buff = t0;
                if bfi {
                    if self.old_t0 < PIT_MAX {
                        self.old_t0 += 1;
                    }
                    t0 = self.old_t0;
                    t0_frac = 0;
                    if self.in_background_noise && self.voiced_hangover > 4 && low_rate {
                        t0 = self.t0_lag_buff;
                    }
                }
                pred_lt_3or6(&mut self.old_exc, EXC, t0, t0_frac, L_SUBFR, true);
            } else {
                (t0, t0_frac) = dec_lag6(index, PIT_MIN_MR122, PIT_MAX, pit_flag, t0);
                if !(!bfi && (pit_flag == 0 || index < 61)) {
                    self.t0_lag_buff = t0;
                    t0 = self.old_t0;
                    t0_frac = 0;
                }
                pred_lt_3or6(&mut self.old_exc, EXC, t0, t0_frac, L_SUBFR, false);
            }

            // Innovation.
            let doubled_sharp = |value: i16| {
                let doubled = i32::from(value) << 1;
                if doubled != i32::from(doubled as i16) { if value > 0 { MAX_16 } else { MIN_16 } } else { doubled as i16 }
            };
            let mut gain_pit = 0;
            let mut pit_sharp;
            match mode {
                Mode::Mr475 | Mode::Mr515 => {
                    let index = next!();
                    let sign = next!();
                    decode_2i40_9bits(subframe_number as i16, sign, index, &mut code);
                    pit_sharp = doubled_sharp(self.sharp);
                }
                Mode::Mr59 => {
                    let index = next!();
                    let sign = next!();
                    decode_2i40_11bits(sign, index, &mut code);
                    pit_sharp = doubled_sharp(self.sharp);
                }
                Mode::Mr67 => {
                    let index = next!();
                    let sign = next!();
                    decode_3i40_14bits(sign, index, &mut code);
                    pit_sharp = doubled_sharp(self.sharp);
                }
                Mode::Mr74 | Mode::Mr795 => {
                    let index = next!();
                    let sign = next!();
                    decode_4i40_17bits(sign, index, &mut code);
                    pit_sharp = doubled_sharp(self.sharp);
                }
                Mode::Mr102 => {
                    dec_8i40_31bits(&parm[cursor..cursor + 7], &mut code);
                    cursor += 7;
                    pit_sharp = doubled_sharp(self.sharp);
                }
                _ => {
                    let index = next!();
                    gain_pit = if bfi { self.ec_gain_p.conceal(self.state) } else { d_gain_pitch(mode, index) };
                    self.ec_gain_p.update(bfi, self.prev_bf, &mut gain_pit);
                    dec_10i40_35bits(&parm[cursor..cursor + 10], &mut code);
                    cursor += 10;
                    pit_sharp = doubled_sharp(gain_pit);
                }
            }
            for i in t0.max(0) as usize..L_SUBFR {
                code[i] = add(code[i], mult(code[i - t0 as usize], pit_sharp));
            }

            // Gains.
            let mut gain_code;
            if mode == Mode::Mr475 || mode <= Mode::Mr74 || mode == Mode::Mr102 {
                let index = if mode == Mode::Mr475 {
                    if even_subframe {
                        index_mr475 = next!();
                    }
                    index_mr475
                } else {
                    next!()
                };
                if !bfi {
                    (gain_pit, gain_code) = dec_gain(&mut self.pred, mode, index, &code, even_subframe);
                } else {
                    gain_pit = self.ec_gain_p.conceal(self.state);
                    gain_code = self.ec_gain_c.conceal(&mut self.pred, self.state);
                }
                self.ec_gain_p.update(bfi, self.prev_bf, &mut gain_pit);
                self.ec_gain_c.update(bfi, self.prev_bf, &mut gain_code);
                pit_sharp = gain_pit.min(SHARPMAX);
                if mode == Mode::Mr102 && self.old_t0 > (L_SUBFR as i16 + 5) {
                    pit_sharp >>= 2;
                }
            } else {
                let index = next!();
                if mode == Mode::Mr795 {
                    gain_pit = if bfi { self.ec_gain_p.conceal(self.state) } else { d_gain_pitch(mode, index) };
                    self.ec_gain_p.update(bfi, self.prev_bf, &mut gain_pit);
                    let index = next!();
                    gain_code = if !bfi { d_gain_code(&mut self.pred, mode, index, &code) } else { self.ec_gain_c.conceal(&mut self.pred, self.state) };
                    self.ec_gain_c.update(bfi, self.prev_bf, &mut gain_code);
                    pit_sharp = gain_pit.min(SHARPMAX);
                } else {
                    gain_code = if !bfi { d_gain_code(&mut self.pred, mode, index, &code) } else { self.ec_gain_c.conceal(&mut self.pred, self.state) };
                    self.ec_gain_c.update(bfi, self.prev_bf, &mut gain_code);
                    pit_sharp = gain_pit;
                }
            }
            if mode != Mode::Mr475 || !even_subframe {
                self.sharp = gain_pit.min(SHARPMAX);
            }
            let pit_sharp = shl(pit_sharp, 1);
            let exc = EXC;
            if pit_sharp > 16384 {
                for i in 0..L_SUBFR {
                    let temp = mult(self.old_exc[exc + i], pit_sharp);
                    let mut tmp = l_mult(temp, gain_pit);
                    if mode == Mode::Mr122 {
                        tmp >>= 1;
                    }
                    excp[i] = round(tmp);
                }
            }
            if !bfi {
                self.ltp_gain_history.copy_within(1.., 0);
                self.ltp_gain_history[8] = gain_pit;
            }
            if (self.prev_bf || bfi) && self.in_background_noise && low_rate {
                if gain_pit > 12288 {
                    gain_pit = ((gain_pit - 12288) >> 1) + 12288;
                }
                if gain_pit > 14745 {
                    gain_pit = 14745;
                }
            }

            // Lissage du gain de l'innovation, excitation, dispersion.
            let mut lsf_i = [0i16; M];
            int_lsf(&prev_lsf, &self.lsf.past_lsf_q, i_subfr, &mut lsf_i);
            let reception = Reception {
                bfi,
                prev_bf: self.prev_bf,
                pdfi,
                prev_pdf: self.prev_pdf,
                background_noise: self.in_background_noise,
                voiced_hangover: self.voiced_hangover,
            };
            let mut gain_code_mix = self.cb_gain.average(mode, gain_code, &lsf_i, &self.lsp_mean_save, reception);
            if mode > Mode::Mr67 && mode != Mode::Mr102 {
                gain_code_mix = gain_code;
            }
            let (pitch_fac, tmp_shift) = if mode <= Mode::Mr102 { (gain_pit, 1) } else { (gain_pit >> 1, 2) };
            let mut exc_enhanced = [0i16; L_SUBFR];
            for i in 0..L_SUBFR {
                exc_enhanced[i] = self.old_exc[exc + i];
                let tmp = l_mult(self.old_exc[exc + i], pitch_fac);
                let tmp = l_mac(tmp, code[i], gain_code);
                self.old_exc[exc + i] = round(l_shl(tmp, tmp_shift));
            }
            self.ph_disp.lock_full = low_rate && self.voiced_hangover > 3 && self.in_background_noise && bfi;
            self.ph_disp.apply(mode, &mut exc_enhanced, gain_code_mix, gain_pit, &mut code, pitch_fac, tmp_shift);

            let mut energy = 0i32;
            for &value in &exc_enhanced {
                energy = l_mac(energy, value, value);
            }
            let (root, exponent) = sqrt_l_exp(energy >> 1);
            let exc_energy = (l_shr(root, (exponent >> 1) + 15) >> 2) as i16;
            if low_rate
                && self.voiced_hangover > 5
                && self.in_background_noise
                && self.state < 4
                && ((pdfi && self.prev_pdf) || bfi || self.prev_bf)
            {
                let careful = pdfi && !bfi;
                ex_ctrl(&mut exc_enhanced, exc_energy, &self.exc_energy_hist, self.voiced_hangover, self.prev_bf, careful);
            }
            if !(self.in_background_noise && (bfi || self.prev_bf) && self.state < 4) {
                self.exc_energy_hist.copy_within(1.., 0);
                self.exc_energy_hist[8] = exc_energy;
            }

            // Synthèse.
            let a = &a_t[subframe_number * MP1..(subframe_number + 1) * MP1];
            let output = &mut synth[i_subfr..i_subfr + L_SUBFR];
            if pit_sharp > 16384 {
                for i in 0..L_SUBFR {
                    excp[i] = add(excp[i], exc_enhanced[i]);
                }
                agc2(&exc_enhanced, &mut excp);
                syn_filt(a, Some(&excp), output, &mut self.mem_syn, false);
            } else {
                syn_filt(a, Some(&exc_enhanced), output, &mut self.mem_syn, false);
            }
            self.mem_syn.copy_from_slice(&output[L_SUBFR - M..]);
            self.old_exc.copy_within(L_SUBFR.., 0);
            self.old_t0 = t0;
        }

        self.in_background_noise = self.background.detect(&self.ltp_gain_history, synth, &mut self.voiced_hangover);
        self.dtx.activity_update(&self.lsf.past_lsf_q, synth);
        self.prev_bf = bfi;
        self.prev_pdf = pdfi;
        lsp_avg(&mut self.lsp_mean_save, &self.lsf.past_lsf_q);
        self.dtx.global_state = new_state;
    }
}
