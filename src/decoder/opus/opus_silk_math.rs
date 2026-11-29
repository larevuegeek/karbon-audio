//! Arithmétique en virgule fixe de SILK (macros de SigProc_FIX.h, Inlines.h) et petites
//! fonctions de traitement du signal partagées (RFC 6716, annexe A). Les débordements que la
//! référence laisse se produire sont reproduits par arithmétique modulaire (`wrapping_*`).

/// `silk_SMULWB` : (a × (i16)b) >> 16.
#[inline(always)]
pub(crate) fn smulwb(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b as i16)) >> 16) as i32
}

/// `silk_SMLAWB` : a + ((b × (i16)c) >> 16).
#[inline(always)]
pub(crate) fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// `silk_SMULWW` : (a × b) >> 16.
#[inline(always)]
pub(crate) fn smulww(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}

/// `silk_SMLAWW` : a + ((b × c) >> 16).
#[inline(always)]
pub(crate) fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulww(b, c))
}

/// `silk_SMULBB` : (i16)a × (i16)b.
#[inline(always)]
pub(crate) fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

/// `silk_SMLABB` : a + (i16)b × (i16)c.
#[inline(always)]
pub(crate) fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbb(b, c))
}

/// `silk_SMMUL` : (a × b) >> 32.
#[inline(always)]
pub(crate) fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// `silk_RSHIFT_ROUND` (décalage ≥ 1).
#[inline(always)]
pub(crate) fn rshift_round(a: i32, shift: u32) -> i32 {
    if shift == 1 { (a >> 1) + (a & 1) } else { ((a >> (shift - 1)) + 1) >> 1 }
}

/// `silk_RSHIFT_ROUND64` (décalage ≥ 1).
#[inline(always)]
pub(crate) fn rshift_round64(a: i64, shift: u32) -> i64 {
    if shift == 1 { (a >> 1) + (a & 1) } else { ((a >> (shift - 1)) + 1) >> 1 }
}

/// `silk_SAT16`.
#[inline(always)]
pub(crate) fn sat16(a: i32) -> i16 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// `silk_ADD_SAT32` : addition saturée.
#[inline(always)]
pub(crate) fn add_sat32(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

/// `silk_LSHIFT_SAT32` : décalage à gauche saturé.
#[inline(always)]
pub(crate) fn lshift_sat32(a: i32, shift: u32) -> i32 {
    a.clamp(i32::MIN >> shift, i32::MAX >> shift) << shift
}

/// `silk_SUB_SAT32` : soustraction saturée.
#[inline(always)]
pub(crate) fn sub_sat32(a: i32, b: i32) -> i32 {
    a.saturating_sub(b)
}

/// `silk_CLZ32` : 32 pour 0.
#[inline(always)]
pub(crate) fn clz32(a: i32) -> i32 {
    (a as u32).leading_zeros() as i32
}

/// `silk_DIV32` : quotient tronqué ; 0 pour un diviseur nul (cas exclu par la référence).
#[inline(always)]
pub(crate) fn div32(a: i32, b: i32) -> i32 {
    if b == 0 { 0 } else { a.wrapping_div(b) }
}

/// `silk_CLZ_FRAC` : zéros de tête et 7 bits suivant le premier 1.
#[inline(always)]
pub(crate) fn clz_frac(a: i32) -> (i32, i32) {
    let lz = clz32(a);
    let frac = ((a as u32).rotate_right((24 - lz).rem_euclid(32) as u32) & 0x7f) as i32;
    (lz, frac)
}

/// `silk_SQRT_APPROX` : racine carrée approchée.
#[inline]
pub(crate) fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let (lz, frac) = clz_frac(x);
    let mut y = if lz & 1 != 0 { 32768 } else { 46214 };
    y >>= lz >> 1;
    smlawb(y, y, smulbb(213, frac))
}

/// `silk_DIV32_varQ` : approximation de (a << q) / b.
pub(crate) fn div32_varq(a: i32, b: i32, q: i32) -> i32 {
    if b == 0 {
        return 0;
    }
    let a_headrm = clz32(a.wrapping_abs()) - 1;
    let a_nrm = a.wrapping_shl(a_headrm.max(0) as u32);
    let b_headrm = clz32(b.wrapping_abs()) - 1;
    let b_nrm = b.wrapping_shl(b_headrm.max(0) as u32);
    let b_inv = div32(i32::MAX >> 2, b_nrm >> 16);
    let mut result = smulwb(a_nrm, b_inv);
    let a_nrm = a_nrm.wrapping_sub(smmul(b_nrm, result).wrapping_shl(3));
    result = smlawb(result, a_nrm, b_inv);
    let lshift = 29 + a_headrm - b_headrm - q;
    if lshift < 0 {
        lshift_sat32(result, (-lshift).min(31) as u32)
    } else if lshift < 32 {
        result >> lshift
    } else {
        0
    }
}

/// `silk_INVERSE32_varQ` : approximation de (1 << q) / b.
pub(crate) fn inverse32_varq(b: i32, q: i32) -> i32 {
    if b == 0 {
        return 0;
    }
    let b_headrm = clz32(b.wrapping_abs()) - 1;
    let b_nrm = b.wrapping_shl(b_headrm.max(0) as u32);
    let b_inv = div32(i32::MAX >> 2, b_nrm >> 16);
    let result = b_inv.wrapping_shl(16);
    let err_q32 = ((1 << 29) - smulwb(b_nrm, b_inv)).wrapping_shl(3);
    let result = smlaww(result, err_q32, b_inv);
    let lshift = 61 - b_headrm - q;
    if lshift <= 0 {
        lshift_sat32(result, (-lshift).min(31) as u32)
    } else if lshift < 32 {
        result >> lshift
    } else {
        0
    }
}

/// `silk_RAND` : générateur congruentiel.
#[inline(always)]
pub(crate) fn silk_rand(seed: i32) -> i32 {
    907_633_515_i32.wrapping_add(seed.wrapping_mul(196_314_165))
}

/// `silk_log2lin` : approximation de 2^(x / 128).
pub(crate) fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    } else if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let out = 1i32.wrapping_shl((in_log_q7 >> 7) as u32);
    let frac = in_log_q7 & 0x7f;
    let poly = smlawb(frac, smulbb(frac, 128 - frac), -174);
    if in_log_q7 < 2048 {
        out.wrapping_add(out.wrapping_mul(poly) >> 7)
    } else {
        out.wrapping_add((out >> 7).wrapping_mul(poly))
    }
}

/// `silk_lin2log` : approximation de 128 × log2(x) (sert à l'encodeur ; gardée pour les tests).
#[allow(dead_code)]
pub(crate) fn lin2log(in_lin: i32) -> i32 {
    let (lz, frac) = clz_frac(in_lin);
    ((31 - lz) << 7) + smlawb(frac, frac * (128 - frac), 179)
}

/// `silk_sum_sqr_shift` (libopus actuel) : énergie et décalage appliqué pour qu'elle tienne
/// sur 32 bits avec deux bits de marge. Un premier passage au décalage maximal choisit le
/// décalage, le second calcule l'énergie.
pub(crate) fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let len = x.len();
    let sq = |v: i16| (i32::from(v) * i32::from(v)) as u32;
    let pass = |shift: u32, start: u32| -> u32 {
        let mut nrg = start;
        let mut i = 0;
        while i + 1 < len {
            let tmp = sq(x[i]).wrapping_add(sq(x[i + 1]));
            nrg = nrg.wrapping_add(tmp >> shift);
            i += 2;
        }
        if i < len {
            nrg = nrg.wrapping_add(sq(x[i]) >> shift);
        }
        nrg
    };
    let max_shift = 31 - (len.max(1) as u32).leading_zeros();
    let nrg = pass(max_shift, len as u32) as i32;
    let shift = 0.max(max_shift as i32 + 3 - clz32(nrg));
    let nrg = pass(shift as u32, 0) as i32;
    (nrg, shift)
}

/// `silk_LPC_analysis_filter` : filtre RIF de blanchiment ; les `order` premières sorties
/// sont nulles. `out` et `input` ont la même longueur.
pub(crate) fn lpc_analysis_filter(out: &mut [i16], input: &[i16], b: &[i16], order: usize) {
    let len = out.len().min(input.len());
    let b = &b[..order];
    for ix in order..len {
        let past = &input[ix - order..ix];
        let mut acc: i32 = 0;
        for (j, &coef) in b.iter().enumerate() {
            acc = acc.wrapping_add(i32::from(past[order - 1 - j]) * i32::from(coef));
        }
        let pred = (i32::from(input[ix]) << 12).wrapping_sub(acc);
        out[ix] = sat16(rshift_round(pred, 12));
    }
    for v in out.iter_mut().take(order.min(len)) {
        *v = 0;
    }
}

/// `silk_bwexpander` : expansion de bande d'un filtre AR (Q12).
pub(crate) fn bwexpander(ar: &mut [i16], mut chirp_q16: i32) {
    let d = ar.len();
    if d == 0 {
        return;
    }
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for v in ar.iter_mut().take(d - 1) {
        *v = rshift_round(chirp_q16.wrapping_mul(i32::from(*v)), 16) as i16;
        chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[d - 1] = rshift_round(chirp_q16.wrapping_mul(i32::from(ar[d - 1])), 16) as i16;
}

/// `silk_bwexpander_32` : expansion de bande d'un filtre AR (32 bits).
pub(crate) fn bwexpander_32(ar: &mut [i32], mut chirp_q16: i32) {
    let d = ar.len();
    if d == 0 {
        return;
    }
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for v in ar.iter_mut().take(d - 1) {
        *v = smulww(chirp_q16, *v);
        chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[d - 1] = smulww(chirp_q16, ar[d - 1]);
}

const INV_PRED_QA: u32 = 24;
const INV_PRED_A_LIMIT: i32 = 16_773_022; // SILK_FIX_CONST(0.99975, 24)

#[inline(always)]
fn mul32_frac_q(a: i32, b: i32, q: u32) -> i32 {
    rshift_round64(i64::from(a) * i64::from(b), q) as i32
}

/// `silk_LPC_inverse_pred_gain` (correctif RFC 8251) : inverse du gain de prédiction (Q30),
/// 0 si le filtre est instable.
pub(crate) fn lpc_inverse_pred_gain(a_q12: &[i16]) -> i32 {
    let order = a_q12.len().min(16);
    let mut a_qa = [[0i32; 16]; 2];
    let mut dc_resp: i32 = 0;
    let first = order & 1;
    for k in 0..order {
        dc_resp += i32::from(a_q12[k]);
        a_qa[first][k] = i32::from(a_q12[k]) << (INV_PRED_QA - 12);
    }
    if dc_resp >= 4096 {
        return 0;
    }
    let mut inv_gain_q30: i32 = 1 << 30;
    let mut new_idx = first;
    let mut k = order.wrapping_sub(1);
    while k > 0 && k < order {
        let a_k = a_qa[new_idx][k];
        if !(-INV_PRED_A_LIMIT..=INV_PRED_A_LIMIT).contains(&a_k) {
            return 0;
        }
        let rc_q31 = -(a_k << (31 - INV_PRED_QA));
        let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
        let mult2q = 32 - clz32(rc_mult1_q30.wrapping_abs());
        let rc_mult2 = inverse32_varq(rc_mult1_q30, mult2q + 30);
        inv_gain_q30 = smmul(inv_gain_q30, rc_mult1_q30).wrapping_shl(2);
        if inv_gain_q30 < MIN_INV_GAIN_Q30 {
            return 0;
        }
        let old_idx = new_idx;
        new_idx = k & 1;
        for n in 0..k {
            let old_n = a_qa[old_idx][n];
            let old_kn = a_qa[old_idx][k - n - 1];
            let tmp = sub_sat32(old_n, mul32_frac_q(old_kn, rc_q31, 31));
            let tmp64 = rshift_round64(i64::from(tmp) * i64::from(rc_mult2), mult2q.max(1) as u32);
            if tmp64 > i64::from(i32::MAX) || tmp64 < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[new_idx][n] = tmp64 as i32;
        }
        k -= 1;
    }
    let a_0 = a_qa[new_idx][0];
    if !(-INV_PRED_A_LIMIT..=INV_PRED_A_LIMIT).contains(&a_0) {
        return 0;
    }
    let rc_q31 = -(a_0 << (31 - INV_PRED_QA));
    let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
    let inv_gain_q30 = smmul(inv_gain_q30, rc_mult1_q30).wrapping_shl(2);
    if inv_gain_q30 < MIN_INV_GAIN_Q30 { 0 } else { inv_gain_q30 }
}

/// `SILK_FIX_CONST(1.0f / MAX_PREDICTION_POWER_GAIN, 30)`.
const MIN_INV_GAIN_Q30: i32 = 107_374;
