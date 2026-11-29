//! AMR-WB : excitation. Hauteur au quart d'échantillon (interpolation sur 32 coefficients),
//! dictionnaire algébrique de 2 à 24 impulsions sur 4 pistes, gains conjoints quantifiés
//! (6 ou 7 bits) avec prédiction MA de l'énergie, masquage des pertes, dispersion de
//! phase, facteur de voisement, contrôle de gain.

use super::amr_wb_ops::{
    add16, deposit_h, div16, dot_product12, extract_h, fxp_mac, int32_to_dpf, log_2, mac16, msu16, mul16_32, mul_32by16, mult16, mult16_r,
    negate, norm_s, normalize, one_ov_sqrt, one_ov_sqrt_norm, power_of_2, round, shl16, shl32, shr32, sub16,
};
use super::amr_wb_tables::{INTER4_2, PH_IMP_LOW, PH_IMP_MID, T_QUA_GAIN6B, T_QUA_GAIN7B};

pub(super) const L_SUBFR: usize = 64;

/// Générateur pseudo-aléatoire 16 bits.
#[inline]
pub(super) fn noise_gen(seed: &mut i16) -> i16 {
    *seed = fxp_mac(*seed, 31821, 13849) as i16;
    *seed
}

/// Prédiction à long terme : `exc[base..base + len]` ← excitation passée retardée de
/// `t0 + frac/4`.
pub(super) fn pred_lt4(exc: &mut [i16], base: usize, t0: i16, frac: i16, len: usize) {
    let mut frac = -frac;
    let mut start = base as isize - isize::from(t0);
    if frac < 0 {
        frac += 4;
        start -= 1;
    }
    let start = (start - 15) as usize;
    let coefficients = &INTER4_2[(3 - frac) as usize * 32..][..32];
    for k in 0..len {
        let mut sum: i32 = 0x2000;
        for (i, &coefficient) in coefficients.iter().enumerate() {
            sum = fxp_mac(exc[start + k + i], coefficient, sum);
        }
        exc[base + k] = (sum >> 14) as i16;
    }
}

const NB_POS: i16 = 16;

fn dec_1p_n1(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let mask = (1i32 << n) - 1;
    let mut pos1 = ((index & mask) as i16).wrapping_add(offset);
    if (index >> n) & 1 == 1 {
        pos1 += NB_POS;
    }
    pos[0] = pos1;
}

fn dec_2p_2n1(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let mask = i32::from(sub16(shl16(1, n), 1));
    let mut pos1 = add32_i16(shr32(index, n) & mask, offset);
    let i = (index >> shl16(n, 1)) & 1;
    let mut pos2 = add16((index & mask) as i16, offset);
    if pos2 < pos1 {
        if i == 1 {
            pos1 += NB_POS;
        } else {
            pos2 += NB_POS;
        }
    } else if i == 1 {
        pos1 += NB_POS;
        pos2 += NB_POS;
    }
    pos[0] = pos1;
    pos[1] = pos2;
}

#[inline]
fn add32_i16(value: i32, offset: i16) -> i16 {
    super::amr_wb_ops::add32(value, i32::from(offset)) as i16
}

fn dec_3p_3n1(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let mask = (1i32 << (2 * n - 1)) - 1;
    let idx = index & mask;
    let mut j = offset;
    if (index >> ((n << 1) - 1)) & 1 != 0 {
        j += 1 << (n - 1);
    }
    dec_2p_2n1(idx, n - 1, j, pos);
    let mask = (1i32 << (n + 1)) - 1;
    let idx = (index >> (n << 1)) & mask;
    dec_1p_n1(idx, n, offset, &mut pos[2..]);
}

fn dec_4p_4n1(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let tmp = (n << 1) - 1;
    let mask = (1i32 << tmp) - 1;
    let idx = index & mask;
    let mut j = offset;
    if (index >> tmp) & 1 != 0 {
        j += 1 << (n - 1);
    }
    dec_2p_2n1(idx, n - 1, j, pos);
    let mask = (1i32 << ((n << 1) + 1)) - 1;
    let idx = (index >> (n << 1)) & mask;
    dec_2p_2n1(idx, n, offset, &mut pos[2..]);
}

fn dec_4p_4n(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let n_1 = n - 1;
    let j = offset + (1 << n_1);
    match (index >> ((n << 2) - 2)) & 3 {
        0 => {
            if (index >> ((n_1 << 2) + 1)) & 1 != 0 {
                dec_4p_4n1(index, n_1, j, pos);
            } else {
                dec_4p_4n1(index, n_1, offset, pos);
            }
        }
        1 => {
            dec_1p_n1(index >> (3 * n_1 + 1), n_1, offset, pos);
            dec_3p_3n1(index, n_1, j, &mut pos[1..]);
        }
        2 => {
            dec_2p_2n1(index >> ((n_1 << 1) + 1), n_1, offset, pos);
            dec_2p_2n1(index, n_1, j, &mut pos[2..]);
        }
        _ => {
            dec_3p_3n1(index >> (n_1 + 1), n_1, offset, pos);
            dec_1p_n1(index, n_1, j, &mut pos[3..]);
        }
    }
}

fn dec_5p_5n(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let n_1 = n - 1;
    let j = add16(offset, shl16(1, n_1));
    let idx = index >> ((n << 1) + 1);
    if (index >> (5 * n - 1)) & 1 != 0 {
        dec_3p_3n1(idx, n_1, j, pos);
    } else {
        dec_3p_3n1(idx, n_1, offset, pos);
    }
    dec_2p_2n1(index, n, offset, &mut pos[3..]);
}

fn dec_6p_6n_2(index: i32, n: i16, offset: i16, pos: &mut [i16]) {
    let n_1 = n - 1;
    let j = offset + (1 << n_1);
    let (mut offset_a, mut offset_b) = (j, j);
    if (index >> (6 * n - 5)) & 1 == 0 {
        offset_a = offset;
    } else {
        offset_b = offset;
    }
    match (index >> (6 * n - 4)) & 3 {
        0 => {
            dec_5p_5n(index >> n, n_1, offset_a, pos);
            dec_1p_n1(index, n_1, offset_a, &mut pos[5..]);
        }
        1 => {
            dec_5p_5n(index >> n, n_1, offset_a, pos);
            dec_1p_n1(index, n_1, offset_b, &mut pos[5..]);
        }
        2 => {
            dec_4p_4n(index >> (2 * n_1 + 1), n_1, offset_a, pos);
            dec_2p_2n1(index, n_1, offset_b, &mut pos[4..]);
        }
        _ => {
            dec_3p_3n1(index >> (3 * n_1 + 1), n_1, offset, pos);
            dec_3p_3n1(index, n_1, j, &mut pos[3..]);
        }
    }
}

fn add_pulses(pos: &[i16], track: usize, code: &mut [i16; L_SUBFR]) {
    for &position in pos {
        let i = (((position & (NB_POS - 1)) << 2) as usize) + track;
        code[i] = if position & NB_POS == 0 { code[i].wrapping_add(512) } else { code[i].wrapping_sub(512) };
    }
}

/// 6,6 kbit/s : 2 impulsions sur 12 bits.
pub(super) fn dec_acelp_2p_in_64(index: i16, code: &mut [i16; L_SUBFR]) {
    code.fill(0);
    let i = ((index >> 5) & 0x3E) as usize;
    code[i] = if (index >> 6) & 32 == 0 { 512 } else { -512 };
    let i = (((index & 0x1F) << 1) + 1) as usize;
    code[i] = if index & 32 == 0 { 512 } else { -512 };
}

/// Autres débits : 4 pistes, `nbbits` bits d'index.
pub(super) fn dec_acelp_4p_in_64(index: &[i16; 8], nbbits: i16, code: &mut [i16; L_SUBFR]) {
    code.fill(0);
    let mut pos = [0i16; 6];
    let combined = |k: usize, shift: u32| (i32::from(index[k]) << shift) + i32::from(index[k + 4]);
    match nbbits {
        20 => {
            for (k, &value) in index.iter().enumerate().take(4) {
                dec_1p_n1(i32::from(value), 4, 0, &mut pos);
                add_pulses(&pos[..1], k, code);
            }
        }
        36 => {
            for (k, &value) in index.iter().enumerate().take(4) {
                dec_2p_2n1(i32::from(value), 4, 0, &mut pos);
                add_pulses(&pos[..2], k, code);
            }
        }
        44 => {
            for (k, &value) in index.iter().enumerate().take(2) {
                dec_3p_3n1(i32::from(value), 4, 0, &mut pos);
                add_pulses(&pos[..3], k, code);
            }
            for (k, &value) in index.iter().enumerate().take(4).skip(2) {
                dec_2p_2n1(i32::from(value), 4, 0, &mut pos);
                add_pulses(&pos[..2], k, code);
            }
        }
        52 => {
            for (k, &value) in index.iter().enumerate().take(4) {
                dec_3p_3n1(i32::from(value), 4, 0, &mut pos);
                add_pulses(&pos[..3], k, code);
            }
        }
        64 => {
            for k in 0..4 {
                dec_4p_4n(combined(k, 14), 4, 0, &mut pos);
                add_pulses(&pos[..4], k, code);
            }
        }
        72 => {
            for k in 0..2 {
                dec_5p_5n(combined(k, 10), 4, 0, &mut pos);
                add_pulses(&pos[..5], k, code);
            }
            for k in 2..4 {
                dec_4p_4n(combined(k, 14), 4, 0, &mut pos);
                add_pulses(&pos[..4], k, code);
            }
        }
        88 => {
            for k in 0..4 {
                dec_6p_6n_2(combined(k, 11), 4, 0, &mut pos);
                add_pulses(&pos[..6], k, code);
            }
        }
        _ => {}
    }
}

/// Préaccentuation de l'innovation (pente).
pub(super) fn preemph(x: &mut [i16; L_SUBFR], mu: i16) {
    for i in (1..L_SUBFR).rev() {
        x[i] = round(msu16(deposit_h(x[i]), x[i - 1], mu));
    }
}

/// Renforcement de la périodicité de l'innovation à la hauteur.
pub(super) fn pit_shrp(x: &mut [i16; L_SUBFR], pit_lag: i16, sharp: i16) {
    for i in pit_lag.max(0) as usize..L_SUBFR {
        x[i] = round(mac16(deposit_h(x[i]), x[i - pit_lag as usize], sharp));
    }
}

/// Remise à l'échelle de `x` par 2^exp.
pub(super) fn scale_signal(x: &mut [i16], exp: i16) {
    if exp > 0 {
        for value in x.iter_mut() {
            *value = round(shl32(deposit_h(*value), exp));
        }
    } else if exp < 0 {
        let exp = (-exp) & 0xF;
        let tmp = (0x0000_8000i32 >> (16 - exp)) as i16;
        let even = x.len() / 2 * 2;
        for value in x.iter_mut().take(even) {
            *value = add16(*value, tmp) >> exp;
        }
    }
}

/// Facteur de voisement (−1 : non voisé, 1 : voisé), Q15.
pub(super) fn voice_factor(exc: &[i16], q_exc: i16, gain_pit: i16, code: &[i16; L_SUBFR], gain_code: i16) -> i16 {
    let (energy, exp1) = dot_product12(exc, exc, L_SUBFR);
    let mut ener1 = extract_h(energy);
    let mut exp1 = sub16(exp1, q_exc << 1);
    let tmp = mul16_32(gain_pit, gain_pit);
    let exp = normalize(tmp);
    let tmp = (tmp.wrapping_shl(exp as u32) >> 16) as i16;
    ener1 = mult16(ener1, tmp);
    exp1 -= exp + 10;
    let (energy, exp2) = dot_product12(code, code, L_SUBFR);
    let mut ener2 = extract_h(energy);
    let exp = norm_s(gain_code);
    let tmp = shl16(gain_code, exp);
    let tmp = mult16(tmp, tmp);
    ener2 = mult16(ener2, tmp);
    let exp2 = exp2 - (exp << 1);
    let i = exp1 - exp2;
    if i >= 0 {
        ener1 >>= 1;
        ener2 >>= (i + 1).min(15);
    } else {
        ener1 >>= (1 - i).min(15);
        ener2 >>= 1;
    }
    let tmp = ener1.wrapping_sub(ener2);
    let ener1 = ener1.wrapping_add(ener2).wrapping_add(1);
    if tmp >= 0 { div16(tmp, ener1) } else { negate(div16(negate(tmp), ener1)) }
}

/// Normalisation de `sig_out` sur l'énergie de `sig_in`.
pub(super) fn agc2(sig_in: &[i16], sig_out: &mut [i16]) {
    let temp = sig_out[0] >> 2;
    let mut s = (i32::from(temp) * i32::from(temp)) << 1;
    for &value in &sig_out[1..] {
        let temp = value >> 2;
        s = mac16(s, temp, temp);
    }
    if s == 0 {
        return;
    }
    let mut exp = normalize(s) - 1;
    let gain_out = round(s.wrapping_shl(exp as u32));
    let temp = sig_in[0] >> 2;
    let mut s = mul16_32(temp, temp);
    for &value in &sig_in[1..] {
        let temp = value >> 2;
        s = mac16(s, temp, temp);
    }
    let g0 = if s == 0 {
        0
    } else {
        let i = normalize(s);
        let gain_in = round(s.wrapping_shl(i as u32));
        exp -= i;
        let s = i32::from(div16(gain_out, gain_in));
        let s = shr32(shl32(s, 7), exp);
        round(shl32(one_ov_sqrt(s), 9))
    };
    for value in sig_out.iter_mut() {
        *value = extract_h(shl32(i32::from(*value) * i32::from(g0), 3));
    }
}

/// Médiane de 5 valeurs centrées sur `x[center]`.
fn median5(x: &[i16], center: usize) -> i16 {
    let (mut x1, mut x2, mut x3, mut x4, mut x5) = (x[center - 2], x[center - 1], x[center], x[center + 1], x[center + 2]);
    if x2 < x1 {
        std::mem::swap(&mut x1, &mut x2);
    }
    if x3 < x1 {
        std::mem::swap(&mut x1, &mut x3);
    }
    if x4 < x1 {
        std::mem::swap(&mut x1, &mut x4);
    }
    if x5 < x1 {
        x5 = x1;
    }
    if x3 < x2 {
        std::mem::swap(&mut x2, &mut x3);
    }
    if x4 < x2 {
        std::mem::swap(&mut x2, &mut x4);
    }
    if x5 < x2 {
        x5 = x2;
    }
    if x4 < x3 {
        x3 = x4;
    }
    if x5 < x3 {
        x3 = x5;
    }
    x3
}

/// État des gains (23 valeurs, disposition d'opencore) : énergies quantifiées passées
/// (0..4), derniers gains (4, 5), gain précédent (6), mémoires des gains (7..12, 12..17,
/// 17..22) et graine du masquage de la hauteur (22).
pub(super) type GainMemory = [i16; 23];

pub(super) fn gain_memory() -> GainMemory {
    let mut memory = [0i16; 23];
    memory[..4].fill(-14336);
    memory[22] = 21845;
    memory
}

/// Paramètres de réception utiles au décodage des gains.
#[derive(Clone, Copy)]
pub(super) struct GainContext {
    pub bfi: bool,
    pub prev_bfi: bool,
    pub state: usize,
    pub unusable: bool,
    pub vad_hist: i16,
}

/// Gains de la sous-trame : (gain de hauteur Q14, gain de l'innovation Q16).
pub(super) fn dec_gain2(index: i16, nbits: i16, code: &[i16; L_SUBFR], ctx: GainContext, mem: &mut GainMemory) -> (i16, i32) {
    const PDOWN_UNUSABLE: [i16; 7] = [32767, 31130, 29491, 24576, 7537, 1638, 328];
    const CDOWN_UNUSABLE: [i16; 7] = [32767, 16384, 8192, 8192, 8192, 4915, 3277];
    const PDOWN_USABLE: [i16; 7] = [32767, 32113, 31457, 24576, 7537, 1638, 328];
    const CDOWN_USABLE: [i16; 7] = [32767, 32113, 32113, 32113, 32113, 32113, 22938];
    const PRED: [i16; 4] = [4096, 3277, 2458, 1638];
    const PAST_GAIN_PIT: usize = 4;
    const PAST_GAIN_CODE: usize = 5;
    const PREV_GC: usize = 6;
    const PBUF: usize = 7;
    const GBUF: usize = 12;
    const PBUF2: usize = 17;

    let (energy, exp) = dot_product12(code, code, L_SUBFR);
    let (energy, exp) = one_ov_sqrt_norm(energy, exp - 24);
    let gcode_inov = extract_h(shl32(energy, exp - 3));

    if ctx.bfi {
        let mut past_gain_pit = median5(mem, PBUF + 2);
        if past_gain_pit > 15565 {
            past_gain_pit = 15565;
        }
        mem[PAST_GAIN_PIT] = past_gain_pit;
        let gain_pit = mult16(if ctx.unusable { PDOWN_UNUSABLE[ctx.state] } else { PDOWN_USABLE[ctx.state] }, past_gain_pit);
        let tmp = median5(mem, GBUF + 2);
        mem[PAST_GAIN_CODE] = if ctx.vad_hist > 2 {
            tmp
        } else {
            mult16(if ctx.unusable { CDOWN_UNUSABLE[ctx.state] } else { CDOWN_USABLE[ctx.state] }, tmp)
        };
        let sum = i32::from(mem[3]) + i32::from(mem[2]) + i32::from(mem[1]) + i32::from(mem[0]);
        mem[3] = mem[2];
        mem[2] = mem[1];
        mem[1] = mem[0];
        let mut qua_ener = ((sum >> 3) as i16).wrapping_sub(3072);
        if qua_ener < -14336 {
            qua_ener = -14336;
        }
        mem[0] = qua_ener;
        mem.copy_within(GBUF + 1..GBUF + 5, GBUF);
        mem.copy_within(PBUF + 1..PBUF + 5, PBUF);
        mem[GBUF + 4] = mem[PAST_GAIN_CODE];
        mem[PBUF + 4] = mem[PAST_GAIN_PIT];
        return (gain_pit, mul16_32(mem[PAST_GAIN_CODE], gcode_inov));
    }

    let mut tmp = shl32(deposit_h(30), 8);
    for k in 0..4 {
        tmp = mac16(tmp, PRED[k], mem[k]);
    }
    let gcode0 = extract_h(tmp);
    let (exp_gcode0, frac) = int32_to_dpf((i32::from(gcode0) * 5443) >> 7);
    let gcode0 = power_of_2(14, frac) as i16;
    let exp_gcode0 = exp_gcode0 - 14;
    let entry = if nbits == 6 { &T_QUA_GAIN6B[(index as usize) << 1..] } else { &T_QUA_GAIN7B[(index as usize) << 1..] };
    let gain_pit = entry[0];
    let g_code = entry[1];
    let mut gain_cod = shl32(mul16_32(g_code, gcode0), exp_gcode0 + 4);
    if ctx.prev_bfi {
        let limit = mul16_32(mem[PREV_GC], 5120);
        if gain_cod > limit && gain_cod > 6_553_600 {
            gain_cod = limit;
        }
    }
    mem[PAST_GAIN_CODE] = round(shl32(gain_cod, 3));
    mem[PAST_GAIN_PIT] = gain_pit;
    mem[PREV_GC] = mem[PAST_GAIN_CODE];
    // Décalage des mémoires tel qu'écrit dans opencore : seule la première case avance.
    mem[GBUF] = mem[GBUF + 1];
    mem[PBUF] = mem[PBUF + 1];
    mem[PBUF2] = mem[PBUF2 + 1];
    mem[GBUF + 4] = mem[PAST_GAIN_CODE];
    mem[PBUF + 4] = mem[PAST_GAIN_PIT];
    mem[PBUF2 + 4] = mem[PAST_GAIN_PIT];
    let (exp, frac) = int32_to_dpf(gain_cod);
    let gain_cod = shl32(mul_32by16(exp, frac, gcode_inov), 3);
    mem[3] = mem[2];
    mem[2] = mem[1];
    mem[1] = mem[0];
    let (exp, frac) = log_2(i32::from(g_code));
    let tmp = mul_32by16(exp - 11, frac, 24660);
    mem[0] = (tmp >> 3) as i16;
    (gain_pit, gain_cod)
}

/// Masquage de la hauteur d'une trame perdue (historique des 5 dernières hauteurs).
pub(super) fn lagconceal(gain_hist: &[i16], lag_hist: &[i16; 5], t0: &mut i16, old_t0: i16, seed: &mut i16, unusable: bool) {
    const ONE_PER_3: i16 = 10923;
    const ONE_PER_LTPHIST: i16 = 6554;
    let last_gain = gain_hist[4];
    let sec_last_gain = gain_hist[3];
    let last_lag = lag_hist[0];
    let min_lag = *lag_hist.iter().min().unwrap();
    let max_lag = *lag_hist.iter().max().unwrap();
    let min_gain = *gain_hist[..5].iter().min().unwrap();
    let lag_dif = sub16(max_lag, min_lag);
    let random_lag = |seed: &mut i16| {
        let mut sorted = *lag_hist;
        sorted.sort_unstable();
        let lag_dif = sub16(sorted[4], sorted[2]).min(40);
        let d2 = mult16(lag_dif >> 1, noise_gen(seed));
        let tmp = add16(add16(sorted[2], sorted[3]), sorted[4]);
        add16(mult16(tmp, ONE_PER_3), d2)
    };
    if unusable {
        if min_gain > 8192 && lag_dif < 10 {
            *t0 = old_t0;
        } else if last_gain > 8192 && sec_last_gain > 8192 {
            *t0 = lag_hist[0];
        } else {
            *t0 = random_lag(seed);
        }
        *t0 = (*t0).min(max_lag).max(min_lag);
        return;
    }
    let mut mean_lag: i16 = 0;
    for &lag in lag_hist {
        mean_lag = add16(mean_lag, lag);
    }
    let mean_lag = mult16(mean_lag, ONE_PER_LTPHIST);
    let tmp = t0.wrapping_sub(max_lag);
    let tmp2 = t0.wrapping_sub(last_lag);
    let keep = (lag_dif < 10 && *t0 > min_lag - 5 && tmp < 5)
        || (last_gain > 8192 && sec_last_gain > 8192 && tmp2 + 10 > 0 && tmp2 < 10)
        || (min_gain < 6554 && last_gain == min_gain && *t0 > min_lag && *t0 < max_lag)
        || (lag_dif < 70 && *t0 > min_lag && *t0 < max_lag)
        || (*t0 > mean_lag && *t0 < max_lag);
    if keep {
        return;
    }
    if (min_gain > 8192 && lag_dif < 10) || (last_gain > 8192 && sec_last_gain > 8192) {
        *t0 = lag_hist[0];
    } else {
        *t0 = random_lag(seed);
    }
    *t0 = (*t0).min(max_lag).max(min_lag);
}

/// Dispersion de phase de l'innovation selon le gain de hauteur et le débit (`mode` :
/// 0 à 6,6 kbit/s, 1 à 8,85 kbit/s, 2 au-delà).
pub(super) fn phase_dispersion(gain_code: i16, gain_pit: i16, code: &mut [i16; L_SUBFR], mode: i16, disp_mem: &mut [i16; 8]) {
    const PITCH_0_9: i16 = 14746;
    const PITCH_0_6: i16 = 9830;
    let mut state: i16 = if gain_pit < PITCH_0_6 {
        0
    } else if gain_pit < PITCH_0_9 {
        1
    } else {
        2
    };
    disp_mem.copy_within(2..7, 3);
    disp_mem[2] = gain_pit;
    if sub16(gain_code, disp_mem[1]) > shl16(disp_mem[1], 1) {
        if state < 2 {
            state += 1;
        }
    } else {
        if disp_mem[2..8].iter().filter(|&&gain| gain < PITCH_0_6).count() > 2 {
            state = 0;
        }
        if state > disp_mem[0] + 1 {
            state -= 1;
        }
    }
    disp_mem[1] = gain_code;
    disp_mem[0] = state;
    let state = state + mode;
    if state < 2 {
        let impulse = if state == 0 { &PH_IMP_LOW } else { &PH_IMP_MID };
        let mut code2 = [0i16; 2 * L_SUBFR];
        for (i, &pulse) in code.iter().enumerate() {
            if pulse != 0 {
                for (j, &tap) in impulse.iter().enumerate() {
                    code2[i + j] = add16(code2[i + j], mult16_r(pulse, tap));
                }
            }
        }
        for i in 0..L_SUBFR {
            code[i] = add16(code2[i], code2[i + L_SUBFR]);
        }
    }
}
