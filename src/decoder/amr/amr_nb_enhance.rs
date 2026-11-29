//! AMR-NB : traitements du décodeur hors flux de bits. Lissage du gain de l'innovation dans le
//! bruit de fond, détection du bruit de fond et du voisement, contrôle de l'énergie de
//! l'excitation après une perte, dispersion de phase de l'innovation aux bas débits.

use super::amr_nb_codebook::L_SUBFR;
use super::amr_nb_filters::{L_FRAME, M};
use super::amr_nb_tables::{PH_IMP_LOW, PH_IMP_LOW_MR795, PH_IMP_MID, PH_IMP_MID_MR795};
use super::amr_ops::{abs_s, add, div_s, l_add, l_mac, l_msu, l_mult, l_shl, l_shr, negate, norm_s, round, shl, shr, sub, MAX_16, MAX_32, MIN_16};
use super::Mode;

/// LSF interpolées de la sous-trame commençant à `i_subfr`.
pub(super) fn int_lsf(lsf_old: &[i16; M], lsf_new: &[i16; M], i_subfr: usize, lsf_out: &mut [i16; M]) {
    for i in 0..M {
        let (old, new) = (lsf_old[i], lsf_new[i]);
        lsf_out[i] = match i_subfr {
            0 => add(old.wrapping_sub(old >> 2), new >> 2),
            40 => (old >> 1).wrapping_add(new >> 1),
            80 => add(old >> 2, new.wrapping_sub(new >> 2)),
            _ => new,
        };
    }
}

/// Moyenne glissante des LSF (constante 0,16).
pub(super) fn lsp_avg(mean: &mut [i16; M], lsp: &[i16; M]) {
    const EXPCONST: i16 = 5243;
    for i in 0..M {
        let tmp = i32::from(mean[i]) << 16;
        let tmp = l_msu(tmp, EXPCONST, mean[i]);
        mean[i] = round(l_mac(tmp, EXPCONST, lsp[i]));
    }
}

const L_CBGAINHIST: usize = 7;

#[derive(Debug, Default)]
pub(super) struct CbGainAverage {
    history: [i16; L_CBGAINHIST],
    pub(super) hang_var: i16,
    pub(super) hang_count: i16,
}

/// État de réception utile aux traitements de la sous-trame.
#[derive(Debug, Clone, Copy)]
pub(super) struct Reception {
    pub bfi: bool,
    pub prev_bf: bool,
    pub pdfi: bool,
    pub prev_pdf: bool,
    pub background_noise: bool,
    pub voiced_hangover: i16,
}

impl CbGainAverage {
    /// Gain de l'innovation lissé selon la stabilité spectrale.
    pub(super) fn average(&mut self, mode: Mode, gain_code: i16, lsp: &[i16; M], lsp_aver: &[i16; M], rx: Reception) -> i16 {
        let mut mix = gain_code;
        self.history.copy_within(1.., 0);
        self.history[L_CBGAINHIST - 1] = gain_code;
        let mut diff: i16 = 0;
        for i in 0..M {
            let tmp1 = abs_s(sub(lsp_aver[i], lsp[i]));
            let shift1 = norm_s(tmp1) - 1;
            let tmp1 = shl(tmp1, shift1);
            let shift2 = norm_s(lsp_aver[i]);
            let tmp2 = shl(lsp_aver[i], shift2);
            let mut value = div_s(tmp1, tmp2);
            let shift = 2 + shift1 - shift2;
            value = if shift >= 0 { shr(value, shift) } else { shl(value, negate(shift)) };
            diff = add(diff, value);
        }
        if diff > 5325 {
            self.hang_var = self.hang_var.wrapping_add(1);
        } else {
            self.hang_var = 0;
        }
        if self.hang_var > 10 {
            self.hang_count = 0;
        }
        let low_rate = matches!(mode, Mode::Mr475 | Mode::Mr515 | Mode::Mr59);
        if mode <= Mode::Mr67 || mode == Mode::Mr102 {
            let tmp_diff = if ((rx.pdfi && rx.prev_pdf) || rx.bfi || rx.prev_bf) && rx.voiced_hangover > 1 && rx.background_noise && low_rate {
                diff.wrapping_sub(4506)
            } else {
                diff.wrapping_sub(3277)
            };
            let tmp1 = tmp_diff.max(0);
            let mut bg_mix = if 2048 < tmp1 { 8192 } else { shl(tmp1, 2) };
            if self.hang_count < 40 || diff > 5325 {
                bg_mix = 8192;
            }
            let mut sum = l_mult(6554, self.history[2]);
            for &value in &self.history[3..] {
                sum = l_mac(sum, 6554, value);
            }
            let mut mean = round(sum);
            if (rx.bfi || rx.prev_bf) && rx.background_noise && low_rate {
                let mut sum = l_mult(4681, self.history[0]);
                for &value in &self.history[1..] {
                    sum = l_mac(sum, 4681, value);
                }
                mean = round(sum);
            }
            let sum = l_mult(bg_mix, mix);
            let sum = l_mac(sum, 8192, mean);
            let sum = l_msu(sum, bg_mix, mean);
            mix = round(l_shl(sum, 2));
        }
        self.hang_count = self.hang_count.wrapping_add(1);
        mix
    }
}

/// Médiane (voir `amr_nb_gain`).
pub(super) fn gmed_n(values: &[i16]) -> i16 {
    let mut work = [0i16; 9];
    work[..values.len()].copy_from_slice(values);
    let mut order = [0usize; 9];
    let mut index = 0;
    for slot in order.iter_mut().take(values.len()) {
        let mut max = -32767;
        for (j, &value) in work[..values.len()].iter().enumerate() {
            if value >= max {
                max = value;
                index = j;
            }
        }
        work[index] = -32768;
        *slot = index;
    }
    values[order[values.len() >> 1]]
}

/// Contrôle de l'énergie de l'excitation (trames perdues dans le bruit de fond).
pub(super) fn ex_ctrl(excitation: &mut [i16; L_SUBFR], exc_energy: i16, history: &[i16; 9], voiced_hangover: i16, prev_bfi: bool, careful: bool) {
    let mut avg_energy = gmed_n(history);
    let mut prev_energy = ((i32::from(history[7]) + i32::from(history[8])) >> 1) as i16;
    if history[8] < prev_energy {
        prev_energy = history[8];
    }
    if exc_energy < avg_energy && exc_energy > 5 {
        let mut test_energy = shl(prev_energy, 2);
        if voiced_hangover < 7 || prev_bfi {
            test_energy = sub(test_energy, prev_energy);
        }
        if avg_energy > test_energy {
            avg_energy = test_energy;
        }
        let exp = norm_s(exc_energy);
        let exc_energy = div_s(16383, shl(exc_energy, exp));
        let t0 = l_shr(l_mult(avg_energy, exc_energy), sub(20, exp)).min(32767);
        let mut scale = t0 as i16;
        if careful && scale > 3072 {
            scale = 3072;
        }
        for value in excitation.iter_mut() {
            *value = l_shr(l_mult(scale, *value), 11) as i16;
        }
    }
}

const L_ENERGYHIST: usize = 60;

/// Détection du bruit de fond d'après l'énergie des trames.
pub(super) struct BackgroundDetector {
    frame_energy_hist: [i16; L_ENERGYHIST],
    bg_hangover: i16,
}

impl Default for BackgroundDetector {
    fn default() -> Self {
        Self { frame_energy_hist: [0; L_ENERGYHIST], bg_hangover: 0 }
    }
}

impl BackgroundDetector {
    /// Bruit de fond en cours ; met à jour la durée depuis le dernier voisement.
    pub(super) fn detect(&mut self, ltp_gain_hist: &[i16; 9], speech: &[i16; L_FRAME], voiced_hangover: &mut i16) -> bool {
        const FRAMEENERGYLIMIT: i16 = 17578;
        const LOWERNOISELIMIT: i16 = 20;
        const UPPERNOISELIMIT: i16 = 1953;
        let mut s = 0i32;
        for &value in speech.iter().rev() {
            let product = i32::from(value) * i32::from(value);
            s = l_add(s, if product != 0x4000_0000 { product << 1 } else { MAX_32 });
        }
        let curr_energy = if s > 0x1FFF_FFFF { MAX_16 } else { (s >> 14) as i16 };
        let frame_energy_min = self.frame_energy_hist.iter().copied().fold(32767, i16::min);
        let shifted = i32::from(frame_energy_min) << 4;
        let noise_floor = if shifted != i32::from(shifted as i16) {
            if shifted > 0 { MAX_16 } else { MIN_16 }
        } else {
            shifted as i16
        };
        let max_energy = self.frame_energy_hist[..L_ENERGYHIST - 4].iter().copied().fold(self.frame_energy_hist[0], i16::max);
        let last_part = 2 * L_ENERGYHIST / 3;
        let max_energy_last_part = self.frame_energy_hist[last_part..].iter().copied().fold(self.frame_energy_hist[last_part], i16::max);
        if max_energy > LOWERNOISELIMIT
            && curr_energy < FRAMEENERGYLIMIT
            && curr_energy > LOWERNOISELIMIT
            && (curr_energy < noise_floor || max_energy_last_part < UPPERNOISELIMIT)
        {
            self.bg_hangover = if self.bg_hangover + 1 > 30 { 30 } else { self.bg_hangover + 1 };
        } else {
            self.bg_hangover = 0;
        }
        let in_background = self.bg_hangover > 1;
        self.frame_energy_hist.copy_within(1.., 0);
        self.frame_energy_hist[L_ENERGYHIST - 1] = curr_energy;
        let ltp_limit = if self.bg_hangover > 15 {
            16383
        } else if self.bg_hangover > 8 {
            15565
        } else {
            13926
        };
        let mut prev_voiced = gmed_n(&ltp_gain_hist[4..]) > ltp_limit;
        if self.bg_hangover > 20 {
            prev_voiced = gmed_n(ltp_gain_hist) > ltp_limit;
        }
        if prev_voiced {
            *voiced_hangover = 0;
        } else {
            *voiced_hangover = (*voiced_hangover + 1).min(10);
        }
        in_background
    }
}

/// Dispersion de phase de l'innovation (bas débits, gain adaptatif faible).
#[derive(Debug, Default)]
pub(super) struct PhaseDispersion {
    gain_mem: [i16; 5],
    prev_state: i16,
    prev_cb_gain: i16,
    pub(super) lock_full: bool,
    onset: i16,
}

impl PhaseDispersion {
    /// Excitation finale dans `x` : `x·pitch_fac + innovation dispersée·cb_gain`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply(&mut self, mode: Mode, x: &mut [i16; L_SUBFR], cb_gain: i16, ltp_gain: i16, inno: &mut [i16; L_SUBFR], pitch_fac: i16, tmp_shift: i16) {
        const PHDTHR1LTP: i16 = 9830;
        const PHDTHR2LTP: i16 = 14746;
        const ONFACTPLUS1: i32 = 16384;
        const ONLENGTH: i16 = 2;
        self.gain_mem.copy_within(0..4, 1);
        self.gain_mem[0] = ltp_gain;
        let mut imp_nr: i16 = if ltp_gain < PHDTHR2LTP { i16::from(ltp_gain > PHDTHR1LTP) } else { 2 };
        let tmp = (i32::from(self.prev_cb_gain) * ONFACTPLUS1) << 1;
        let tmp = if tmp > 0x1FFF_FFFF {
            MAX_32
        } else if tmp < -536_870_912 {
            i32::MIN
        } else {
            tmp << 2
        };
        if cb_gain > round(tmp) {
            self.onset = ONLENGTH;
        } else if self.onset > 0 {
            self.onset -= 1;
        }
        if self.onset == 0 && self.gain_mem.iter().filter(|&&gain| gain < PHDTHR1LTP).count() > 2 {
            imp_nr = 0;
        }
        if imp_nr > self.prev_state + 1 && self.onset == 0 {
            imp_nr -= 1;
        }
        if imp_nr < 2 && self.onset > 0 {
            imp_nr += 1;
        }
        if cb_gain < 10 {
            imp_nr = 2;
        }
        if self.lock_full {
            imp_nr = 0;
        }
        self.prev_state = imp_nr;
        self.prev_cb_gain = cb_gain;

        if !matches!(mode, Mode::Mr122 | Mode::Mr102 | Mode::Mr74) && imp_nr < 2 {
            let saved = *inno;
            inno.fill(0);
            let impulse: &[i16; 40] = match (mode == Mode::Mr795, imp_nr) {
                (true, 0) => &PH_IMP_LOW_MR795,
                (true, _) => &PH_IMP_MID_MR795,
                (false, 0) => &PH_IMP_LOW,
                (false, _) => &PH_IMP_MID,
            };
            for (position, &pulse) in saved.iter().enumerate() {
                if pulse == 0 {
                    continue;
                }
                for (k, &tap) in impulse.iter().enumerate() {
                    let target = (position + k) % L_SUBFR;
                    let value = ((i32::from(pulse) * i32::from(tap)) >> 15) as i16;
                    inno[target] = add(inno[target], value);
                }
            }
        }
        for i in 0..L_SUBFR {
            let tmp = l_mult(x[i], pitch_fac);
            let tmp = l_add(tmp, (i32::from(inno[i]) * i32::from(cb_gain)) << 1);
            x[i] = round(l_shl(tmp, tmp_shift));
        }
    }
}
