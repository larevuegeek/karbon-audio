//! Fréquences spectrales de raies normalisées (NLSF) de SILK : déquantification, stabilisation
//! et conversion en coefficients LPC (RFC 6716, sections 4.2.7.5.3 à 4.2.7.5.8).

use super::opus_silk_math::{
    bwexpander_32, div32, lpc_inverse_pred_gain, rshift_round, rshift_round64, sat16, smlawb, smulbb, sqrt_approx,
};
use super::opus_silk_tables::{SILK_LSFCOSTAB_FIX_Q12, SilkNlsfCodebook};

pub(crate) const MAX_LPC_ORDER: usize = 16;
const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const NLSF_QUANT_LEVEL_ADJ_Q10: i32 = 102; // SILK_FIX_CONST(0.1, 10)
const NLSF_W_Q: u32 = 2;
const MAX_STABILIZE_LOOPS: usize = 20;
const MAX_LPC_STABILIZE_ITERATIONS: i32 = 16;
const MIN_INV_PRED_GAIN_Q30: i32 = 107_374; // SILK_FIX_CONST(1.0 / 1e4, 30)

/// `silk_NLSF_unpack` : indices des tables d'entropie et prédicteurs pour un vecteur du 1er étage.
pub(crate) fn nlsf_unpack(
    ec_ix: &mut [i16; MAX_LPC_ORDER],
    pred_q8: &mut [u8; MAX_LPC_ORDER],
    cb: &SilkNlsfCodebook,
    cb1_index: usize,
) {
    let order = cb.order;
    let base = cb1_index * order / 2;
    for i in (0..order).step_by(2) {
        let entry = cb.ec_sel.get(base + i / 2).copied().unwrap_or(0) as usize;
        ec_ix[i] = (((entry >> 1) & 7) * (2 * NLSF_QUANT_MAX_AMPLITUDE as usize + 1)) as i16;
        pred_q8[i] = cb.pred_q8[i + (entry & 1) * (order - 1)];
        ec_ix[i + 1] = (((entry >> 5) & 7) * (2 * NLSF_QUANT_MAX_AMPLITUDE as usize + 1)) as i16;
        pred_q8[i + 1] = cb.pred_q8[i + ((entry >> 4) & 1) * (order - 1) + 1];
    }
}

/// `silk_NLSF_decode` : vecteur NLSF quantifié (Q15) à partir des indices.
pub(crate) fn nlsf_decode(
    nlsf_q15: &mut [i16; MAX_LPC_ORDER],
    indices: &[i8; MAX_LPC_ORDER + 1],
    cb: &SilkNlsfCodebook,
) {
    let order = cb.order;
    let cb1_index = (indices[0].max(0) as usize).min(cb.n_vectors - 1);
    let element = &cb.cb1_nlsf_q8[cb1_index * order..(cb1_index + 1) * order];
    for i in 0..order {
        nlsf_q15[i] = (i32::from(element[i]) << 7) as i16;
    }
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1_index);

    // Déquantification prédictive des résidus (silk_NLSF_residual_dequant).
    let mut res_q10 = [0i16; MAX_LPC_ORDER];
    let mut out_q10: i32 = 0;
    for i in (0..order).rev() {
        let pred = smulbb(out_q10, i32::from(pred_q8[i])) >> 8;
        out_q10 = i32::from(indices[i + 1]) << 10;
        if out_q10 > 0 {
            out_q10 -= NLSF_QUANT_LEVEL_ADJ_Q10;
        } else if out_q10 < 0 {
            out_q10 += NLSF_QUANT_LEVEL_ADJ_Q10;
        }
        out_q10 = smlawb(pred, out_q10, cb.quant_step_size_q16);
        res_q10[i] = out_q10 as i16;
    }

    // Poids de Laroia du vecteur du 1er étage.
    let mut weights = [0i16; MAX_LPC_ORDER];
    nlsf_weights_laroia(&mut weights[..order], &nlsf_q15[..order]);

    for i in 0..order {
        let w_q9 = sqrt_approx(i32::from(weights[i]) << (18 - NLSF_W_Q));
        let value = i32::from(nlsf_q15[i]) + div32(i32::from(res_q10[i]) << 14, w_q9);
        nlsf_q15[i] = value.clamp(0, 32767) as i16;
    }
    nlsf_stabilize(&mut nlsf_q15[..order], cb.delta_min_q15);
}

/// `silk_NLSF_VQ_weights_laroia` : poids de faible complexité (Q2).
fn nlsf_weights_laroia(weights: &mut [i16], nlsf_q15: &[i16]) {
    let d = nlsf_q15.len();
    let inv = |delta: i32| div32(1 << (15 + NLSF_W_Q), delta.max(1));
    let mut tmp1 = inv(i32::from(nlsf_q15[0]));
    let mut tmp2 = inv(i32::from(nlsf_q15[1]) - i32::from(nlsf_q15[0]));
    weights[0] = (tmp1 + tmp2).min(32767) as i16;
    let mut k = 1;
    while k < d - 1 {
        tmp1 = inv(i32::from(nlsf_q15[k + 1]) - i32::from(nlsf_q15[k]));
        weights[k] = (tmp1 + tmp2).min(32767) as i16;
        tmp2 = inv(i32::from(nlsf_q15[k + 2]) - i32::from(nlsf_q15[k + 1]));
        weights[k + 1] = (tmp1 + tmp2).min(32767) as i16;
        k += 2;
    }
    tmp1 = inv((1 << 15) - i32::from(nlsf_q15[d - 1]));
    weights[d - 1] = (tmp1 + tmp2).min(32767) as i16;
}

/// `silk_NLSF_stabilize` (correctif RFC 8251) : impose les écarts minimaux entre NLSF.
pub(crate) fn nlsf_stabilize(nlsf: &mut [i16], delta_min: &[i16]) {
    let l = nlsf.len();
    let dm = |i: usize| i32::from(delta_min[i]);
    for _ in 0..MAX_STABILIZE_LOOPS {
        let mut min_diff = i32::from(nlsf[0]) - dm(0);
        let mut index = 0;
        for i in 1..l {
            let diff = i32::from(nlsf[i]) - (i32::from(nlsf[i - 1]) + dm(i));
            if diff < min_diff {
                min_diff = diff;
                index = i;
            }
        }
        let diff = (1 << 15) - (i32::from(nlsf[l - 1]) + dm(l));
        if diff < min_diff {
            min_diff = diff;
            index = l;
        }
        if min_diff >= 0 {
            return;
        }
        if index == 0 {
            nlsf[0] = delta_min[0];
        } else if index == l {
            nlsf[l - 1] = ((1 << 15) - dm(l)) as i16;
        } else {
            let mut min_center: i32 = 0;
            for k in 0..index {
                min_center += dm(k);
            }
            min_center += dm(index) >> 1;
            let mut max_center: i32 = 1 << 15;
            for k in (index + 1..=l).rev() {
                max_center -= dm(k);
            }
            max_center -= dm(index) >> 1;
            let sum = i32::from(nlsf[index - 1]) + i32::from(nlsf[index]);
            let center = limit(rshift_round(sum, 1), min_center, max_center) as i16;
            nlsf[index - 1] = (i32::from(center) - (dm(index) >> 1)) as i16;
            nlsf[index] = (i32::from(nlsf[index - 1]) + dm(index)) as i16;
        }
    }
    // Repli : tri par insertion puis écarts imposés.
    for i in 1..l {
        let value = nlsf[i];
        let mut j = i;
        while j > 0 && value < nlsf[j - 1] {
            nlsf[j] = nlsf[j - 1];
            j -= 1;
        }
        nlsf[j] = value;
    }
    nlsf[0] = nlsf[0].max(delta_min[0]);
    for i in 1..l {
        let floor = sat16(i32::from(nlsf[i - 1]) + dm(i));
        nlsf[i] = nlsf[i].max(floor);
    }
    nlsf[l - 1] = i32::from(nlsf[l - 1]).min((1 << 15) - dm(l)) as i16;
    for i in (0..l - 1).rev() {
        nlsf[i] = i32::from(nlsf[i]).min(i32::from(nlsf[i + 1]) - dm(i + 1)) as i16;
    }
}

/// `silk_LIMIT` (bornes éventuellement inversées).
#[inline(always)]
fn limit(a: i32, limit1: i32, limit2: i32) -> i32 {
    if limit1 > limit2 {
        if a > limit1 {
            limit1
        } else if a < limit2 {
            limit2
        } else {
            a
        }
    } else if a > limit2 {
        limit2
    } else if a < limit1 {
        limit1
    } else {
        a
    }
}

const NLSF2A_QA: u32 = 16;
const ORDERING16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
const ORDERING10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];

/// `silk_NLSF2A_find_poly`.
fn nlsf2a_find_poly(out: &mut [i32], c_lsf: &[i32], stride_start: usize, dd: usize) {
    let c = |k: usize| c_lsf[stride_start + 2 * k];
    out[0] = 1 << NLSF2A_QA;
    out[1] = c(0).wrapping_neg();
    for k in 1..dd {
        let ftmp = c(k);
        let mul = |v: i32| rshift_round64(i64::from(ftmp) * i64::from(v), NLSF2A_QA) as i32;
        out[k + 1] = out[k - 1].wrapping_shl(1).wrapping_sub(mul(out[k]));
        let mut n = k;
        while n > 1 {
            out[n] = out[n].wrapping_add(out[n - 2].wrapping_sub(mul(out[n - 1])));
            n -= 1;
        }
        out[1] = out[1].wrapping_sub(ftmp);
    }
}

/// `silk_NLSF2A` : coefficients LPC (Q12) stables à partir des NLSF (Q15) ; ordre 10 ou 16.
pub(crate) fn nlsf2a(a_q12: &mut [i16], nlsf: &[i16]) {
    let d = nlsf.len();
    let ordering: &[usize] = if d == 16 { &ORDERING16 } else { &ORDERING10 };
    let mut cos_lsf_qa = [0i32; MAX_LPC_ORDER];
    for k in 0..d {
        let value = i32::from(nlsf[k]).max(0);
        let f_int = ((value >> (15 - 7)) as usize).min(127);
        let f_frac = value - ((f_int as i32) << (15 - 7));
        let cos_val = i32::from(SILK_LSFCOSTAB_FIX_Q12[f_int]);
        let delta = i32::from(SILK_LSFCOSTAB_FIX_Q12[f_int + 1]) - cos_val;
        cos_lsf_qa[ordering[k]] = rshift_round((cos_val << 8) + delta * f_frac, 20 - NLSF2A_QA);
    }
    let dd = d >> 1;
    let mut p = [0i32; MAX_LPC_ORDER / 2 + 1];
    let mut q = [0i32; MAX_LPC_ORDER / 2 + 1];
    nlsf2a_find_poly(&mut p, &cos_lsf_qa, 0, dd);
    nlsf2a_find_poly(&mut q, &cos_lsf_qa, 1, dd);

    let mut a32_qa1 = [0i32; MAX_LPC_ORDER];
    for k in 0..dd {
        let ptmp = p[k + 1].wrapping_add(p[k]);
        let qtmp = q[k + 1].wrapping_sub(q[k]);
        a32_qa1[k] = qtmp.wrapping_neg().wrapping_sub(ptmp);
        a32_qa1[d - k - 1] = qtmp.wrapping_sub(ptmp);
    }
    let a32 = &mut a32_qa1[..d];

    // Limite l'amplitude des coefficients pour qu'ils tiennent sur 16 bits.
    let mut iteration = 0;
    while iteration < 10 {
        let mut maxabs: i32 = 0;
        let mut idx = 0;
        for (k, &v) in a32.iter().enumerate() {
            let absval = v.wrapping_abs();
            if absval > maxabs {
                maxabs = absval;
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, NLSF2A_QA + 1 - 12);
        if maxabs > i32::from(i16::MAX) {
            maxabs = maxabs.min(163_838);
            let sc_q16 = 65_470 - div32((maxabs - i32::from(i16::MAX)) << 14, (maxabs * (idx as i32 + 1)) >> 2);
            bwexpander_32(a32, sc_q16);
        } else {
            break;
        }
        iteration += 1;
    }
    if iteration == 10 {
        for k in 0..d {
            a_q12[k] = sat16(rshift_round(a32[k], NLSF2A_QA + 1 - 12));
            a32[k] = i32::from(a_q12[k]) << (NLSF2A_QA + 1 - 12);
        }
    } else {
        for k in 0..d {
            a_q12[k] = rshift_round(a32[k], NLSF2A_QA + 1 - 12) as i16;
        }
    }
    for i in 0..MAX_LPC_STABILIZE_ITERATIONS {
        if lpc_inverse_pred_gain(&a_q12[..d]) < MIN_INV_PRED_GAIN_Q30 {
            bwexpander_32(a32, 65536 - (2 << i));
            for k in 0..d {
                a_q12[k] = rshift_round(a32[k], NLSF2A_QA + 1 - 12) as i16;
            }
        } else {
            break;
        }
    }
}
