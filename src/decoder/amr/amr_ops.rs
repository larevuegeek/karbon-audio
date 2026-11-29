//! Opérateurs de base en virgule fixe des codecs AMR (ETSI), tels qu'opencore-amr les
//! implémente en C, particularités comprises : `L_mac` rend `MAX_32` pour −1 × −1 quel que
//! soit l'accumulateur, `norm_s(-1)` vaut 14, `shl` d'un décalage négatif de 15 ou plus rend
//! 0, la saturation des filtres de synthèse… L'indicateur de débordement n'est pas tenu :
//! le décodeur ne le consulte qu'à un endroit où il est toujours nul.

pub(super) const MAX_16: i16 = i16::MAX;
pub(super) const MIN_16: i16 = i16::MIN;
pub(super) const MAX_32: i32 = i32::MAX;
pub(super) const MIN_32: i32 = i32::MIN;

#[inline]
fn saturate(value: i32) -> i16 {
    value.clamp(i32::from(MIN_16), i32::from(MAX_16)) as i16
}

#[inline]
pub(super) fn add(a: i16, b: i16) -> i16 {
    saturate(i32::from(a) + i32::from(b))
}

#[inline]
pub(super) fn sub(a: i16, b: i16) -> i16 {
    saturate(i32::from(a) - i32::from(b))
}

#[inline]
pub(super) fn mult(a: i16, b: i16) -> i16 {
    let product = (i32::from(a) * i32::from(b)) >> 15;
    if product > 0x7FFF { MAX_16 } else { product as i16 }
}


#[inline]
pub(super) fn l_mult(a: i16, b: i16) -> i32 {
    let product = i32::from(a) * i32::from(b);
    if product != 0x4000_0000 { product << 1 } else { MAX_32 }
}

#[inline]
pub(super) fn l_add(a: i32, b: i32) -> i32 {
    let sum = a.wrapping_add(b);
    if (a ^ b) >= 0 && (sum ^ a) < 0 {
        if a < 0 { MIN_32 } else { MAX_32 }
    } else {
        sum
    }
}

#[inline]
pub(super) fn l_sub(a: i32, b: i32) -> i32 {
    let diff = a.wrapping_sub(b);
    if (a ^ b) < 0 && (diff ^ a) < 0 {
        if a < 0 { MIN_32 } else { MAX_32 }
    } else {
        diff
    }
}

#[inline]
pub(super) fn l_mac(acc: i32, a: i16, b: i16) -> i32 {
    let product = i32::from(a) * i32::from(b);
    if product == 0x4000_0000 {
        return MAX_32;
    }
    let sum = (product << 1).wrapping_add(acc);
    if (acc ^ product) > 0 && (sum ^ acc) < 0 {
        if acc < 0 { MIN_32 } else { MAX_32 }
    } else {
        sum
    }
}

#[inline]
pub(super) fn l_msu(acc: i32, a: i16, b: i16) -> i32 {
    l_sub(acc, l_mult(a, b))
}

/// Addition saturée d'un produit décalé (`product32 << 1`) à `l_product`, sans le cas
/// −1 × −1 (utilisé par `Mpy_32`).
#[inline]
fn add_half_product(l_product: i32, product32: i32) -> i32 {
    let sum = l_product.wrapping_add(product32 << 1);
    if (l_product ^ product32) > 0 && (sum ^ l_product) < 0 {
        if l_product < 0 { MIN_32 } else { MAX_32 }
    } else {
        sum
    }
}


/// Produit d'un nombre 32 bits (hi, lo) par un nombre 16 bits.
#[inline]
pub(super) fn mpy_32_16(hi: i16, lo: i16, b: i16) -> i32 {
    let product = i32::from(hi) * i32::from(b);
    let product = if product != 0x4000_0000 { product << 1 } else { MAX_32 };
    add_half_product(product, (i32::from(lo) * i32::from(b)) >> 15)
}

#[inline]
pub(super) fn negate(a: i16) -> i16 {
    if a == MIN_16 { MAX_16 } else { -a }
}

#[inline]
pub(super) fn shl(a: i16, shift: i16) -> i16 {
    if shift < 0 {
        let shift = -i32::from(shift);
        if shift < 15 { a >> shift } else { 0 }
    } else {
        let out = (i32::from(a).wrapping_shl(shift as u32)) as i16;
        if i32::from(out).wrapping_shr(shift as u32) != i32::from(a) { (a >> 15) ^ MAX_16 } else { out }
    }
}

#[inline]
pub(super) fn shr(a: i16, shift: i16) -> i16 {
    if shift == 0 {
        a
    } else if shift > 0 {
        a >> shift.min(15)
    } else {
        let shift = (-i32::from(shift)).min(15) as u32;
        let out = (i32::from(a) << shift) as i16;
        if (out >> shift) != a {
            if a > 0 { MAX_16 } else { MIN_16 }
        } else {
            out
        }
    }
}

#[inline]
pub(super) fn shr_r(a: i16, shift: i16) -> i16 {
    if shift > 15 {
        return 0;
    }
    let out = shr(a, shift);
    if shift > 0 && a & (1 << (shift - 1)) != 0 { out.wrapping_add(1) } else { out }
}

#[inline]
pub(super) fn l_shl(a: i32, shift: i16) -> i32 {
    if shift > 0 {
        let out = a.wrapping_shl(shift as u32);
        if out.wrapping_shr(shift as u32) != a { (a >> 31) ^ MAX_32 } else { out }
    } else {
        let shift = -i32::from(shift);
        if shift < 31 { a >> shift } else { 0 }
    }
}

#[inline]
pub(super) fn l_shr(a: i32, shift: i16) -> i32 {
    if shift > 0 {
        if shift < 31 { a >> shift } else { 0 }
    } else {
        let shift = (-i32::from(shift)) as u32;
        let out = a.wrapping_shl(shift);
        if out.wrapping_shr(shift) != a { (a >> 31) ^ MAX_32 } else { out }
    }
}

#[inline]
pub(super) fn l_shr_r(a: i32, shift: i16) -> i32 {
    if shift > 31 {
        return 0;
    }
    let out = l_shr(a, shift);
    if shift > 0 && a & (1i32 << (shift - 1)) != 0 { out.wrapping_add(1) } else { out }
}

/// Arrondi d'un 32 bits vers ses 16 bits forts.
#[inline]
pub(super) fn round(a: i32) -> i16 {
    (l_add(a, 0x8000) >> 16) as i16
}

#[inline]
pub(super) fn abs_s(a: i16) -> i16 {
    let y = a.wrapping_sub(i16::from(a < 0));
    y ^ (y >> 15)
}


/// Décalage à gauche qui normalise `a` (variante d'opencore : 14 pour −1).
#[inline]
pub(super) fn norm_s(a: i16) -> i16 {
    if a == 0 {
        return 0;
    }
    let y = a.wrapping_sub(i16::from(a < 0));
    let mut value = y ^ (y >> 15);
    let mut count = 0;
    loop {
        if value & 0x4000 != 0 {
            return count;
        }
        count += 1;
        if value & 0x2000 != 0 {
            return count;
        }
        count += 1;
        if value & 0x1000 != 0 {
            return count;
        }
        count += 1;
        if value & 0x0800 != 0 {
            return count;
        }
        count += 1;
        value = value.wrapping_shl(4);
    }
}

#[inline]
pub(super) fn norm_l(a: i32) -> i16 {
    if a == 0 {
        return 0;
    }
    let y = a.wrapping_sub(i32::from(a < 0));
    let mut value = y ^ (y >> 31);
    let mut count = 0;
    loop {
        if value & 0x4000_0000 != 0 {
            return count;
        }
        count += 1;
        if value & 0x2000_0000 != 0 {
            return count;
        }
        count += 1;
        if value & 0x1000_0000 != 0 {
            return count;
        }
        count += 1;
        if value & 0x0800_0000 != 0 {
            return count;
        }
        count += 1;
        value = value.wrapping_shl(4);
    }
}

/// Division fractionnaire `a / b` (0 ≤ a ≤ b), sur 15 bits.
pub(super) fn div_s(a: i16, b: i16) -> i16 {
    if a > b || a < 0 {
        return 0;
    }
    if a == 0 {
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





use super::amr_nb_tables::{INV_SQRT_TBL, LOG2_TBL, POW2_TBL, SQRT_L_TBL};

/// Logarithme en base 2 d'un nombre déjà normalisé de `exp` positions : (exposant, fraction).
pub(super) fn log2_norm(x: i32, exp: i16) -> (i16, i16) {
    if x <= 0 {
        return (0, 0);
    }
    let x = x >> 10;
    let i = ((x >> 15) as i16 - 32) as usize;
    let a = x & 0x7FFF;
    let y = (i32::from(LOG2_TBL[i]) << 16).wrapping_sub((i32::from(LOG2_TBL[i] - LOG2_TBL[i + 1]) * a) << 1);
    (30 - exp, (y >> 16) as i16)
}

pub(super) fn log2(x: i32) -> (i16, i16) {
    let exp = norm_l(x);
    log2_norm(x.wrapping_shl(exp as u32), exp)
}

/// 2^(exposant + fraction), fraction en Q15.
pub(super) fn pow2(exponent: i16, fraction: i16) -> i32 {
    let x = l_mult(fraction, 32);
    let i = ((x >> 16) as i16 & 31) as usize;
    let a = ((x >> 1) & 0x7FFF) as i16;
    let x = i32::from(POW2_TBL[i]) << 16;
    let x = l_msu(x, POW2_TBL[i] - POW2_TBL[i + 1], a);
    l_shr_r(x, 30 - exponent)
}

/// Racine carrée : renvoie la mantisse et écrit l'exposant (pair) dans `exp`.
pub(super) fn sqrt_l_exp(x: i32) -> (i32, i16) {
    if x <= 0 {
        return (0, 0);
    }
    let e = norm_l(x) & !1;
    let x = l_shl(x, e) >> 10;
    let mut i = ((x >> 15) as i16) & 63;
    let a = (x as i16) & 0x7FFF;
    if i > 15 {
        i -= 16;
    }
    let i = i as usize;
    let y = i32::from(SQRT_L_TBL[i]) << 16;
    (l_msu(y, SQRT_L_TBL[i] - SQRT_L_TBL[i + 1], a), e)
}

/// 1 / racine carrée, en Q30 réduit.
pub(super) fn inv_sqrt(x: i32) -> i32 {
    if x <= 0 {
        return 0x3FFF_FFFF;
    }
    let exp = norm_l(x);
    let mut x = x.wrapping_shl(exp as u32);
    let mut exp = 30 - exp;
    if exp & 1 == 0 {
        x >>= 1;
    }
    exp = (exp >> 1) + 1;
    let x = x >> 9;
    let i = ((x >> 16) as i16 - 16) as usize;
    let a = ((x >> 1) as i16) & 0x7FFF;
    let y = (i32::from(INV_SQRT_TBL[i]) << 16).wrapping_sub((i32::from(INV_SQRT_TBL[i] - INV_SQRT_TBL[i + 1]) * i32::from(a)) << 1);
    y >> exp
}
