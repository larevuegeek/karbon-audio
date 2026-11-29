//! AMR-NB : dictionnaire algébrique (impulsions de l'innovation, 2 à 10 par sous-trame selon
//! le débit) et dictionnaire adaptatif (hauteur au tiers ou au sixième d'échantillon,
//! prédiction par interpolation de l'excitation passée).

use super::amr_nb_tables::{DGRAY, INTER_6_PRED_LT, STARTPOS};
use super::amr_ops::{add, l_mult, l_shr, mult, negate, shl, sub};

pub(super) const L_SUBFR: usize = 40;

/// Impulsion de valeur ±8 192 (8 191 si le bit de signe vaut 1).
fn place_pulses(cod: &mut [i16; L_SUBFR], positions: &[i16], mut sign: i16) {
    cod.fill(0);
    for &position in positions {
        cod[position as usize] = (sign & 1) * 16383 - 8192;
        sign >>= 1;
    }
}

/// 4,75 et 5,15 kbit/s : 2 impulsions, 9 bits.
pub(super) fn decode_2i40_9bits(sub_nr: i16, sign: i16, index: i16, cod: &mut [i16; L_SUBFR]) {
    let j = (index & 64) >> 3;
    let mut k = (shl(sub_nr, 1) + j) as usize;
    let first = (index & 7) * 5 + STARTPOS[k];
    k += 1;
    let second = ((index >> 3) & 7) * 5 + STARTPOS[k];
    place_pulses(cod, &[first, second], sign);
}

/// 5,9 kbit/s : 2 impulsions, 11 bits.
pub(super) fn decode_2i40_11bits(sign: i16, index: i16, cod: &mut [i16; L_SUBFR]) {
    let j = index & 1;
    let mut index = index >> 1;
    let first = (index & 7) * 5 + j * 2 + 1;
    index >>= 3;
    let j = index & 3;
    index >>= 2;
    let i = index & 7;
    let second = if j == 3 { i * 5 + 4 } else { i * 5 + j };
    place_pulses(cod, &[first, second], sign);
}

/// 6,7 kbit/s : 3 impulsions, 14 bits.
pub(super) fn decode_3i40_14bits(sign: i16, index: i16, cod: &mut [i16; L_SUBFR]) {
    let first = (index & 7) * 5;
    let mut index = index >> 3;
    let j = index & 1;
    index >>= 1;
    let second = (index & 7) * 5 + j * 2 + 1;
    index >>= 3;
    let j = index & 1;
    index >>= 1;
    let third = (index & 7) * 5 + j * 2 + 2;
    place_pulses(cod, &[first, second, third], sign);
}

/// 7,4 et 7,95 kbit/s : 4 impulsions, 17 bits, positions en code de Gray.
pub(super) fn decode_4i40_17bits(sign: i16, index: i16, cod: &mut [i16; L_SUBFR]) {
    let gray = |value: i16| DGRAY[(value & 7) as usize];
    let first = gray(index) * 5;
    let index = index >> 3;
    let second = gray(index) * 5 + 1;
    let index = index >> 3;
    let third = gray(index) * 5 + 2;
    let index = index >> 3;
    let j = index & 1;
    let fourth = gray(index >> 1) * 5 + 3 + j;
    place_pulses(cod, &[first, second, third, fourth], sign);
}

/// Trois positions codées sur 10 bits (7 bits forts en base 5, 3 bits faibles).
fn decompress10(msbs: i16, lsbs: i16, index1: usize, index2: usize, index3: usize, pos: &mut [i16; 8]) {
    let msbs = msbs.min(124);
    let ia = mult(msbs, 1311);
    let ia = msbs - (l_mult(ia, 25) >> 1) as i16;
    let ib = mult(ia, 6554);
    let ib = shl(ia - (l_mult(ib, 5) >> 1) as i16, 1);
    let ic = lsbs - ((lsbs >> 2) << 2);
    pos[index1] = ib + (ic & 1);
    let ib = shl(mult(ia, 6554), 1);
    pos[index2] = ib + (ic >> 1);
    let ib = lsbs >> 2;
    let ic = shl(mult(msbs, 1311), 1);
    pos[index3] = add(ib, ic);
}

/// 10,2 kbit/s : 8 impulsions, 31 bits (4 signes, positions groupées).
pub(super) fn dec_8i40_31bits(index: &[i16], cod: &mut [i16; L_SUBFR]) {
    const PULSE: i16 = 8191;
    let mut pos = [0i16; 8];
    decompress10(index[4] >> 3, index[4] & 7, 0, 4, 1, &mut pos);
    decompress10(index[5] >> 3, index[5] & 7, 2, 6, 5, &mut pos);
    let msbs = index[6] >> 2;
    let lsbs = index[6] & 3;
    let ia = (l_shr(l_mult(msbs, 25), 1) as i16).wrapping_add(12);
    let msbs0_24 = ia >> 5;
    let ia = mult(msbs0_24, 6554) & 1;
    let ib = mult(msbs0_24, 6554);
    let mut ib = msbs0_24 - (l_mult(ib, 5) >> 1) as i16;
    if ia == 1 {
        ib = 4 - ib;
    }
    pos[3] = add(shl(ib, 1), lsbs & 1);
    pos[7] = shl(mult(msbs0_24, 6554), 1) + (lsbs >> 1);

    cod.fill(0);
    for track in 0..4 {
        let pos1 = (pos[track] << 2) + track as i16;
        let mut sign = if index[track] == 0 { PULSE } else { -PULSE };
        if pos1 < L_SUBFR as i16 {
            cod[pos1 as usize] = sign;
        }
        let pos2 = (pos[track + 4] << 2) + track as i16;
        if pos2 < pos1 {
            sign = negate(sign);
        }
        if pos2 < L_SUBFR as i16 {
            cod[pos2 as usize] = cod[pos2 as usize].wrapping_add(sign);
        }
    }
}

/// 12,2 kbit/s : 10 impulsions, 35 bits.
pub(super) fn dec_10i40_35bits(index: &[i16], cod: &mut [i16; L_SUBFR]) {
    cod.fill(0);
    for track in 0..5 {
        let value = index[track];
        let pos1 = (DGRAY[(value & 7) as usize] * 5) as usize + track;
        let mut sign: i16 = if (value >> 3) & 1 == 0 { 4096 } else { -4096 };
        cod[pos1] = sign;
        let pos2 = (DGRAY[(index[track + 5] & 7) as usize] * 5) as usize + track;
        if pos2 < pos1 {
            sign = negate(sign);
        }
        cod[pos2] = cod[pos2].wrapping_add(sign);
    }
}

/// Hauteur au tiers d'échantillon (tous les débits sauf 12,2 kbit/s) : `(T0, T0_frac)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn dec_lag3(index: i16, t0_min: i16, t0_max: i16, i_subfr: i16, t0_prev: i16, flag4: bool) -> (i16, i16) {
    if i_subfr == 0 {
        if index < 197 {
            let t0 = mult(index + 2, 10923) + 19;
            let i = (t0 << 1) + t0;
            (t0, index - i + 58)
        } else {
            (index - 112, 0)
        }
    } else if !flag4 {
        let i = (((i32::from(index) + 2) * 10923) >> 15) as i16 - 1;
        let t0 = i + t0_min;
        let i = i + (i << 1);
        (t0, index - 2 - i)
    } else {
        let mut tmp_lag = t0_prev;
        if sub(tmp_lag, t0_min) > 5 {
            tmp_lag = t0_min + 5;
        }
        if t0_max - tmp_lag > 4 {
            tmp_lag = t0_max - 4;
        }
        if index < 4 {
            (tmp_lag - 5 + index, 0)
        } else if index < 12 {
            let i = (((i32::from(index) - 5) * 10923) >> 15) as i16 - 1;
            let t0 = i + tmp_lag;
            let i = i + (i << 1);
            (t0, index - 9 - i)
        } else {
            (index - 12 + tmp_lag + 1, 0)
        }
    }
}

/// Hauteur au sixième d'échantillon (12,2 kbit/s) ; `t0` : hauteur de la sous-trame
/// précédente, pour les sous-trames codées en écart.
pub(super) fn dec_lag6(index: i16, pit_min: i16, pit_max: i16, i_subfr: i16, t0: i16) -> (i16, i16) {
    if i_subfr == 0 {
        if index < 463 {
            let lag = ((((i32::from(index) + 5) * 5462) >> 15) as i16) + 17;
            let i = ((lag << 1) + lag) << 1;
            (lag, index - i + 105)
        } else {
            (index - 368, 0)
        }
    } else {
        let mut t0_min = t0 - 5;
        if t0_min < pit_min {
            t0_min = pit_min;
        }
        let mut t0_max = t0_min + 9;
        if t0_max > pit_max {
            t0_max = pit_max;
            t0_min = t0_max - 9;
        }
        let _ = t0_max;
        let i = ((((i32::from(index) + 5) * 5462) >> 15) as i16) - 1;
        let lag = i + t0_min;
        let i = (i + (i << 1)) << 1;
        (lag, index - 3 - i)
    }
}

/// Prédiction à long terme : `exc[base..base + len]` reçoit l'excitation passée retardée de
/// `t0 + frac` (frac en tiers si `flag3`, sinon en sixièmes), interpolée par un filtre de
/// 2 × 10 coefficients.
pub(super) fn pred_lt_3or6(exc: &mut [i16], base: usize, t0: i16, frac: i16, len: usize, flag3: bool) {
    let mut frac = -frac;
    if flag3 {
        frac <<= 1;
    }
    let mut start = base as isize - isize::from(t0);
    if frac < 0 {
        frac += 6;
        start -= 1;
    }
    let frac = frac as usize;
    for j in 0..len {
        let center = (start + j as isize) as usize;
        let mut sum: i32 = 0x4000;
        for i in 0..10 {
            sum = sum
                .wrapping_add(i32::from(exc[center - i]) * i32::from(INTER_6_PRED_LT[frac + 6 * i]))
                .wrapping_add(i32::from(exc[center + 1 + i]) * i32::from(INTER_6_PRED_LT[6 - frac + 6 * i]));
        }
        exc[base + j] = (sum >> 15) as i16;
    }
}
