//! AMR-WB : synthèse d'une sous-trame. Bande basse à 12,8 kHz (filtre LPC en double
//! précision, désaccentuation, passe-haut à 50 Hz), suréchantillonnée à 16 kHz ; bande
//! haute de 6 à 7 kHz reconstruite à partir d'un bruit mis en forme (énergie de la bande
//! basse, pente, gain transmis à 23,85 kbit/s), filtrée puis ajoutée.

use super::amr_wb_excitation::{noise_gen, L_SUBFR};
use super::amr_wb_lpc::{isf_extrapolation, isp_az, syn_filt_32, wb_syn_filt, weight_lpc, M, M16K};
use super::amr_wb_ops::{add16, div16, dot_product12, extract_h, fxp_mac, mac16, mult16, normalize, one_ov_sqrt_norm, round, shl1_round, shl16, shl32};
use super::amr_wb_tables::{FIR_6K_7K, FIR_7K, FIR_UP, HP_GAIN};

pub(super) const L_SUBFR16K: usize = 80;
const PREEMPH_FAC: i16 = 22282;
const L_FIR: usize = 30;
const NB_COEF_UP: usize = 12;

/// Mémoires de la synthèse.
pub(super) struct SynthesisState {
    pub mem_syn_hi: [i16; M],
    pub mem_syn_lo: [i16; M],
    pub mem_deemph: i16,
    pub mem_sig_out: [i16; 6],
    pub mem_hp400: [i16; 6],
    pub mem_oversamp: [i16; 2 * NB_COEF_UP],
    pub mem_hf: [i16; L_FIR],
    pub mem_hf3: [i16; L_FIR],
    pub mem_syn_hf: [i16; M16K],
    pub seed2: i16,
}

impl Default for SynthesisState {
    fn default() -> Self {
        Self {
            mem_syn_hi: [0; M],
            mem_syn_lo: [0; M],
            mem_deemph: 0,
            mem_sig_out: [0; 6],
            mem_hp400: [0; 6],
            mem_oversamp: [0; 2 * NB_COEF_UP],
            mem_hf: [0; L_FIR],
            mem_hf3: [0; L_FIR],
            mem_syn_hf: [0; M16K],
            seed2: 21845,
        }
    }
}

fn deemphasis_32(hi: &[i16], lo: &[i16], y: &mut [i16], mu: i16, mem: &mut i16) {
    let mut previous = *mem;
    for i in 0..y.len() {
        let tmp = (i32::from(hi[i]) << 16).wrapping_add(i32::from(lo[i]) << 4);
        let tmp = shl32(tmp, 3);
        let tmp = shl32(fxp_mac(previous, mu, tmp), 1);
        y[i] = round(tmp);
        previous = y[i];
    }
    *mem = previous;
}

/// Passe-haut du second ordre en double précision (coefficients de 50 ou 400 Hz).
fn highpass_50hz(signal: &mut [i16], mem: &mut [i16; 6]) {
    let [mut y2_hi, mut y2_lo, mut y1_hi, mut y1_lo, mut x0, mut x1] = *mem;
    for value in signal.iter_mut() {
        let mut tmp1 = fxp_mac(y1_lo, 16211, 8192);
        tmp1 = fxp_mac(y2_lo, -8021, tmp1);
        let mut tmp2 = i32::from(y1_hi) * 32422;
        tmp2 = fxp_mac(y2_hi, -16042, tmp2);
        let x2 = x1;
        x1 = x0;
        x0 = *value;
        tmp2 = fxp_mac(x2, 8106, tmp2);
        tmp2 = fxp_mac(x1, -16212, tmp2);
        tmp2 = fxp_mac(x0, 8106, tmp2);
        let tmp1 = (tmp1 >> 14).wrapping_add(tmp2).wrapping_shl(2);
        y2_hi = y1_hi;
        y2_lo = y1_lo;
        y1_hi = (tmp1 >> 16) as i16;
        y1_lo = (tmp1.wrapping_sub(i32::from(y1_hi) << 16) >> 1) as i16;
        *value = shl1_round(tmp1);
    }
    *mem = [y2_hi, y2_lo, y1_hi, y1_lo, x0, x1];
}

fn highpass_400hz(signal: &mut [i16], mem: &mut [i16; 6]) {
    let [mut y2_hi, mut y2_lo, mut y1_hi, mut y1_lo, mut x0, mut x1] = *mem;
    for value in signal.iter_mut() {
        let mut tmp1 = fxp_mac(y1_lo, 29280, 8192);
        let mut tmp2 = i32::from(y1_hi) * 29280;
        tmp1 = fxp_mac(y2_lo, -14160, tmp1);
        tmp2 = fxp_mac(y2_hi, -14160, tmp2);
        let x2 = x1;
        x1 = x0;
        x0 = *value;
        tmp2 = fxp_mac(x2, 915, tmp2);
        tmp2 = fxp_mac(x1, -1830, tmp2);
        tmp2 = fxp_mac(x0, 915, tmp2);
        let tmp1 = (tmp1 >> 13).wrapping_add(tmp2.wrapping_shl(2));
        y2_hi = y1_hi;
        y2_lo = y1_lo;
        *value = (tmp1.wrapping_add(0x8000) >> 16) as i16;
        y1_hi = (tmp1 >> 16) as i16;
        y1_lo = (tmp1.wrapping_sub(i32::from(y1_hi) << 16) >> 1) as i16;
    }
    *mem = [y2_hi, y2_lo, y1_hi, y1_lo, x0, x1];
}

/// 12,8 → 16 kHz : 64 échantillons → 80, filtres d'interpolation de 24 coefficients.
fn oversamp_12k8_to_16k(input: &[i16], output: &mut [i16], mem: &mut [i16; 2 * NB_COEF_UP]) {
    let mut signal = [0i16; 2 * NB_COEF_UP + L_SUBFR];
    signal[..2 * NB_COEF_UP].copy_from_slice(mem);
    signal[2 * NB_COEF_UP..].copy_from_slice(input);
    let sig_d = NB_COEF_UP;
    let mut frac = 1i16;
    for (j, out) in output.iter_mut().enumerate() {
        let i = ((j as i32 * 6554) >> 13) as usize;
        frac -= 1;
        if frac != 0 {
            let fir = &FIR_UP[(4 - frac) as usize * 24..][..24];
            let start = sig_d + i - 11;
            let mut sum: i32 = 0x2000;
            for (k, &coefficient) in fir.iter().enumerate() {
                sum = fxp_mac(signal[start + k], coefficient, sum);
            }
            *out = (shl32(sum, 2) >> 16) as i16;
        } else {
            *out = signal[sig_d + i];
            frac = 5;
        }
    }
    mem.copy_from_slice(&signal[L_SUBFR..L_SUBFR + 2 * NB_COEF_UP]);
}

/// Passe-bande 6 à 7 kHz (31 coefficients symétriques, extrêmes −32).
fn band_pass_6k_7k(signal: &mut [i16], mem: &mut [i16; L_FIR]) {
    let mut x = [0i16; L_FIR + L_SUBFR16K];
    x[..L_FIR].copy_from_slice(mem);
    for (i, &value) in signal.iter().enumerate() {
        x[L_FIR + i] = value >> 2;
    }
    for (n, out) in signal.iter_mut().enumerate() {
        let mut sum: i32 = 0x4000;
        sum = sum.wrapping_sub(i32::from(x[n + L_FIR]) << 5);
        sum = sum.wrapping_sub(i32::from(x[n]) << 5);
        for j in 1..L_FIR {
            sum = fxp_mac(x[n + j], FIR_6K_7K[j], sum);
        }
        *out = (sum >> 15) as i16;
    }
    mem.copy_from_slice(&x[L_SUBFR16K..]);
}

/// Passe-bas 7 kHz (23,85 kbit/s).
fn low_pass_filt_7k(signal: &mut [i16], mem: &mut [i16; L_FIR]) {
    let mut x = [0i16; L_FIR + L_SUBFR16K];
    x[..L_FIR].copy_from_slice(mem);
    x[L_FIR..].copy_from_slice(signal);
    for (n, out) in signal.iter_mut().enumerate() {
        let edges = x[n].wrapping_add(x[n + L_FIR]);
        let mut sum = fxp_mac(edges, FIR_7K[0], 0x4000);
        for j in 1..L_FIR {
            sum = fxp_mac(x[n + j], FIR_7K[j], sum);
        }
        *out = (sum >> 15) as i16;
    }
    mem.copy_from_slice(&x[L_SUBFR16K..]);
}

/// Paramètres de la sous-trame.
pub(super) struct SubframeSynthesis<'a> {
    pub aq: &'a [i16],
    pub q_new: i16,
    /// Indice du gain de la bande haute (23,85 kbit/s).
    pub hf_gain_index: i16,
    /// ISF interpolées (6,6 kbit/s, parole).
    pub hf_isf: &'a [i16; M],
    pub nb_bits: i16,
    pub speech: bool,
    pub bfi: bool,
    pub vad_hist: i16,
}

/// Synthétise 80 échantillons à 16 kHz dans `synth16k` à partir de l'excitation `exc`
/// (modifiée).
pub(super) fn synthesize(st: &mut SynthesisState, params: SubframeSynthesis, exc: &mut [i16], synth16k: &mut [i16]) {
    let mut synth_hi = [0i16; M + L_SUBFR];
    let mut synth_lo = [0i16; M + L_SUBFR];
    synth_hi[..M].copy_from_slice(&st.mem_syn_hi);
    synth_lo[..M].copy_from_slice(&st.mem_syn_lo);
    syn_filt_32(params.aq, M, &exc[..L_SUBFR], params.q_new, &mut synth_hi, &mut synth_lo);
    st.mem_syn_hi.copy_from_slice(&synth_hi[L_SUBFR..]);
    st.mem_syn_lo.copy_from_slice(&synth_lo[L_SUBFR..]);
    let mut synth = [0i16; L_SUBFR];
    deemphasis_32(&synth_hi[M..], &synth_lo[M..], &mut synth, PREEMPH_FAC, &mut st.mem_deemph);
    highpass_50hz(&mut synth, &mut st.mem_sig_out);
    oversamp_12k8_to_16k(&synth, &mut synth16k[..L_SUBFR16K], &mut st.mem_oversamp);

    // Bruit de la bande haute, à l'énergie de l'excitation.
    let mut hf = [0i16; L_SUBFR16K];
    for value in hf.iter_mut() {
        *value = noise_gen(&mut st.seed2) >> 3;
    }
    for value in exc[..L_SUBFR].iter_mut() {
        *value = add16(*value, 4) >> 3;
    }
    let q_new = params.q_new - 3;
    let (energy, exp_ener) = dot_product12(exc, exc, L_SUBFR);
    let ener = extract_h(energy);
    let exp_ener = exp_ener - (q_new << 1);
    let (energy, mut exp) = dot_product12(&hf, &hf, L_SUBFR16K);
    let mut tmp = extract_h(energy);
    if tmp > ener {
        tmp >>= 1;
        exp += 1;
    }
    let (value, exp) = one_ov_sqrt_norm(i32::from(div16(tmp, ener)) << 16, exp - exp_ener);
    let scale = (shl32(value, exp + 1) >> 16) as i16;
    for value in hf.iter_mut() {
        *value = ((i32::from(*value) * i32::from(scale)) >> 15) as i16;
    }

    // Pente de la bande basse : gain de la bande haute.
    highpass_400hz(&mut synth, &mut st.mem_hp400);
    let mut energy = mac16(1, synth[0], synth[0]);
    let mut correlation = 1i32;
    for i in 1..L_SUBFR {
        energy = mac16(energy, synth[i], synth[i]);
        correlation = mac16(correlation, synth[i], synth[i - 1]);
    }
    let exp = normalize(energy);
    let ener = (energy.wrapping_shl(exp as u32) >> 16) as i16;
    let tmp = (correlation.wrapping_shl(exp as u32) >> 16) as i16;
    let fac = if tmp > 0 { div16(tmp, ener) } else { 0 };
    let gain1 = 32767 - fac;
    let gain2 = shl16(mult16(gain1, 20480), 1);
    let mut tmp = if params.vad_hist > 0 { gain2.wrapping_sub(1) } else { gain1.wrapping_sub(1) };
    if tmp != 0 {
        tmp += 1;
    }
    if tmp < 3277 {
        tmp = 3277;
    }
    if params.nb_bits >= super::amr_wb_decoder::NBBITS_24K && !params.bfi {
        let gain = HP_GAIN[params.hf_gain_index as usize];
        for value in hf.iter_mut() {
            *value = mult16(*value, gain).wrapping_shl(1);
        }
    } else {
        for value in hf.iter_mut() {
            *value = mult16(*value, tmp);
        }
    }

    if params.nb_bits <= super::amr_wb_decoder::NBBITS_7K && params.speech {
        let mut hf_isf = [0i16; M16K];
        hf_isf[..M].copy_from_slice(params.hf_isf);
        isf_extrapolation(&mut hf_isf);
        let mut hf_a = [0i16; M16K + 1];
        isp_az(&hf_isf, &mut hf_a, M16K, false);
        let mut ap = [0i16; M16K + 1];
        weight_lpc(&hf_a, &mut ap, 29491, M16K);
        wb_syn_filt(&ap, M16K, None, &mut hf, &mut st.mem_syn_hf, true);
    } else {
        let mut ap = [0i16; M16K + 1];
        weight_lpc(params.aq, &mut ap, 19661, M);
        wb_syn_filt(&ap, M, None, &mut hf, &mut st.mem_syn_hf[M16K - M..], true);
    }
    band_pass_6k_7k(&mut hf, &mut st.mem_hf);
    if params.nb_bits >= super::amr_wb_decoder::NBBITS_24K {
        low_pass_filt_7k(&mut hf, &mut st.mem_hf3);
    }
    for (out, &value) in synth16k.iter_mut().zip(&hf) {
        *out = add16(*out, value);
    }
}
