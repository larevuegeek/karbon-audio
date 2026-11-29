//! Opérateurs en virgule fixe d'AMR-WB, tels qu'opencore-amr les écrit pour ce décodeur
//! (différents de ceux d'AMR-NB : arrondi sans saturation, décalages masqués sur 4 ou 5
//! bits, normalisation propre) ; débordements des sommes « fxp » en arithmétique modulaire.

use super::amr_wb_tables::{LOG2_NORM_TABLE, TABLE_ISQRT, TABLE_POW2};

pub(super) const MAX_16: i16 = i16::MAX;
pub(super) const MIN_16: i16 = i16::MIN;
pub(super) const MAX_32: i32 = i32::MAX;

#[inline]
pub(super) fn negate(a: i16) -> i16 {
    if a == MIN_16 { MAX_16 } else { -a }
}

#[inline]
pub(super) fn shl16(a: i16, shift: i16) -> i16 {
    if shift < 0 {
        a >> ((-shift) & 0xF)
    } else {
        let shift = (shift & 0xF) as u32;
        let out = (i32::from(a) << shift) as i16;
        if (out >> shift) != a { (a >> 15) ^ MAX_16 } else { out }
    }
}

#[inline]
pub(super) fn shl32(a: i32, shift: i16) -> i32 {
    if shift > 0 {
        let out = a.wrapping_shl(shift as u32);
        if out.wrapping_shr(shift as u32) != a { (a >> 31) ^ MAX_32 } else { out }
    } else {
        a >> ((-shift) & 0xF)
    }
}

#[inline]
pub(super) fn shr32(a: i32, shift: i16) -> i32 {
    if shift >= 0 {
        a >> (shift & 0x1F)
    } else {
        let shift = ((-shift) & 0x1F) as u32;
        let out = a.wrapping_shl(shift);
        if out.wrapping_shr(shift) != a { (a >> 31) ^ MAX_32 } else { out }
    }
}

#[inline]
fn saturate16(value: i32) -> i16 {
    if (value >> 15) != (value >> 31) { ((value >> 31) ^ i32::from(MAX_16)) as i16 } else { value as i16 }
}

#[inline]
pub(super) fn add16(a: i16, b: i16) -> i16 {
    saturate16(i32::from(a) + i32::from(b))
}

#[inline]
pub(super) fn sub16(a: i16, b: i16) -> i16 {
    saturate16(i32::from(a) - i32::from(b))
}

#[inline]
pub(super) fn mult16(a: i16, b: i16) -> i16 {
    saturate16((i32::from(a) * i32::from(b)) >> 15)
}

#[inline]
pub(super) fn mult16_r(a: i16, b: i16) -> i16 {
    saturate16((i32::from(a) * i32::from(b) + 0x4000) >> 15)
}

#[inline]
pub(super) fn add32(a: i32, b: i32) -> i32 {
    let out = a.wrapping_add(b);
    if (a ^ b) >= 0 && (out ^ a) < 0 { (a >> 31) ^ MAX_32 } else { out }
}

#[inline]
pub(super) fn sub32(a: i32, b: i32) -> i32 {
    let out = a.wrapping_sub(b);
    if (a ^ b) < 0 && (out ^ a) < 0 { (a >> 31) ^ MAX_32 } else { out }
}

#[inline]
pub(super) fn mul16_32(a: i16, b: i16) -> i32 {
    let product = i32::from(a) * i32::from(b);
    if product != 0x4000_0000 { product << 1 } else { MAX_32 }
}

#[inline]
pub(super) fn mac16(acc: i32, a: i16, b: i16) -> i32 {
    add32(acc, mul16_32(a, b))
}

#[inline]
pub(super) fn msu16(acc: i32, a: i16, b: i16) -> i32 {
    sub32(acc, mul16_32(a, b))
}

/// Arrondi vers 16 bits, sans saturation (sauf MAX_32).
#[inline]
pub(super) fn round(a: i32) -> i16 {
    let a = if a != MAX_32 { a.wrapping_add(0x8000) } else { a };
    (a >> 16) as i16
}

#[inline]
pub(super) fn shl1_round(a: i32) -> i16 {
    if (a << 1) >> 1 == a { (a.wrapping_add(0x4000) >> 15) as i16 } else { (((a >> 31) ^ MAX_32) >> 16) as i16 }
}

#[inline]
pub(super) fn mul_32by16(hi: i16, lo: i16, n: i16) -> i32 {
    ((i32::from(hi) * i32::from(n)).wrapping_add((i32::from(lo) * i32::from(n)) >> 15)).wrapping_shl(1)
}

/// `acc + a·b` modulaire.
#[inline]
pub(super) fn fxp_mac(a: i16, b: i16, acc: i32) -> i32 {
    acc.wrapping_add(i32::from(a) * i32::from(b))
}

#[inline]
pub(super) fn fxp_mul32_by_16b(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b.wrapping_shl(16))) >> 32) as i32
}

#[inline]
pub(super) fn extract_h(a: i32) -> i16 {
    (a >> 16) as i16
}

#[inline]
pub(super) fn deposit_h(a: i16) -> i32 {
    i32::from(a) << 16
}

/// Décalage normalisant d'AMR-WB (par paliers, puis affinage sur 4 bits).
pub(super) fn normalize(x: i32) -> i16 {
    let mut i: i16 = if x > 0x0FFF_FFFF {
        0
    } else if x > 0x00FF_FFFF {
        3
    } else if x > 0x0000_FFFF {
        if x > 0x000F_FFFF { 7 } else { 11 }
    } else if x > 0x0000_00FF {
        if x > 0x0000_0FFF { 15 } else { 19 }
    } else if x > 0x0000_000F {
        23
    } else {
        27
    };
    let shifted = x.wrapping_shl(i as u32);
    match shifted & 0x7800_0000 {
        0x0800_0000 => i += 3,
        0x1800_0000 | 0x1000_0000 => i += 2,
        0x2800_0000 | 0x2000_0000 | 0x3800_0000 | 0x3000_0000 => i += 1,
        _ => {}
    }
    i
}

#[inline]
pub(super) fn norm_s(x: i16) -> i16 {
    normalize(i32::from(x)) - 16
}

pub(super) fn shr_rnd(a: i16, shift: i16) -> i16 {
    let mut out = a >> (shift & 0xF);
    if shift != 0 && a & (1 << (shift - 1)) != 0 {
        out = out.wrapping_add(1);
    }
    out
}

pub(super) fn div16(a: i16, b: i16) -> i16 {
    if a > b || a < 0 || a == 0 {
        return 0;
    }
    if a == b {
        return MAX_16;
    }
    let mut out: i16 = 0;
    let mut num = i32::from(a);
    let denom = i32::from(b);
    for _ in 0..5 {
        out = out.wrapping_shl(3);
        num <<= 3;
        if num >= denom << 2 {
            num -= denom << 2;
            out |= 4;
        }
        if num >= denom << 1 {
            num -= denom << 1;
            out |= 2;
        }
        if num >= denom {
            num -= denom;
            out |= 1;
        }
    }
    out
}

/// 1/√(frac·2^exp) normalisé : (mantisse, exposant).
pub(super) fn one_ov_sqrt_norm(frac: i32, exp: i16) -> (i32, i16) {
    if frac <= 0 {
        return (0x7FFF_FFFF, 0);
    }
    let mut frac = frac;
    if exp & 1 == 1 {
        frac >>= 1;
    }
    let exp = negate((exp - 1) >> 1);
    frac >>= 9;
    let i = extract_h(frac) - 16;
    frac >>= 1;
    let a = (frac as i16) & 0x7FFF;
    let i = i as usize;
    let out = msu16(deposit_h(TABLE_ISQRT[i]), TABLE_ISQRT[i] - TABLE_ISQRT[i + 1], a);
    (out, exp)
}

pub(super) fn one_ov_sqrt(x: i32) -> i32 {
    let exp = normalize(x);
    let (frac, exp) = one_ov_sqrt_norm(x.wrapping_shl(exp as u32), 31 - exp);
    shl32(frac, exp)
}

pub(super) fn power_of_2(exponent: i16, fraction: i16) -> i32 {
    let x = i32::from(fraction) << 5;
    let i = (fraction >> 10) as usize;
    let a = (x as i16) & 0x7FFF;
    let mut x = i32::from(TABLE_POW2[i]) << 15;
    x -= i32::from(TABLE_POW2[i] - TABLE_POW2[i + 1]) * i32::from(a);
    let exp = 29 - exponent;
    if exp != 0 {
        // Décalages hors bornes : masqués comme sur x86.
        x = x.wrapping_shr(exp as u32).wrapping_add(x.wrapping_shr((exp - 1) as u32) & 1);
    }
    x
}

/// Produit scalaire `1 + 2·Σ x·y` saturé, normalisé : (valeur, exposant).
pub(super) fn dot_product12(x: &[i16], y: &[i16], len: usize) -> (i32, i16) {
    let mut sum = 1i32;
    for i in 0..len / 8 * 8 {
        sum = mac16(sum, x[i], y[i]);
    }
    let shift = normalize(sum);
    (sum.wrapping_shl(shift as u32), 30 - shift)
}

pub(super) fn lg2_normalized(x: i32, exp: i16) -> (i16, i16) {
    if x <= 0 {
        return (0, 0);
    }
    let x = x >> 9;
    let i = (extract_h(x) - 32) as usize;
    let a = ((x >> 1) as i16) & 0x7FFF;
    let y = msu16(deposit_h(LOG2_NORM_TABLE[i]), LOG2_NORM_TABLE[i] - LOG2_NORM_TABLE[i + 1], a);
    (30 - exp, extract_h(y))
}

pub(super) fn log_2(x: i32) -> (i16, i16) {
    let exp = normalize(x);
    lg2_normalized(shl32(x, exp), exp)
}

#[inline]
pub(super) fn int32_to_dpf(value: i32) -> (i16, i16) {
    let hi = (value >> 16) as i16;
    (hi, (value.wrapping_sub(i32::from(hi) << 16) >> 1) as i16)
}

pub(super) fn mpy_dpf_32(hi1: i16, lo1: i16, hi2: i16, lo2: i16) -> i32 {
    let value = mul16_32(hi1, hi2);
    let value = mac16(value, mult16(hi1, lo2), 1);
    mac16(value, mult16(lo1, hi2), 1)
}
