//! Stéréo de SILK : prédicteurs milieu/côté et conversion en gauche/droite
//! (RFC 6716, 4.2.7.1 et 4.2.8 ; stereo_decode_pred.c, stereo_MS_to_LR.c).

use super::opus_range_decoder::OpusRangeDecoder;
use super::opus_silk_math::{div32, rshift_round, sat16, smlabb, smlawb, smulbb, smulwb};
use super::opus_silk_tables::{
    SILK_STEREO_ONLY_CODE_MID_ICDF, SILK_STEREO_PRED_JOINT_ICDF, SILK_STEREO_PRED_QUANT_Q13, SILK_UNIFORM3_ICDF,
    SILK_UNIFORM5_ICDF,
};

const STEREO_INTERP_LEN_MS: usize = 8;
const HALF_SUB_STEP_Q16: i32 = 6554; // SILK_FIX_CONST(0.5 / STEREO_QUANT_SUB_STEPS, 16)

/// État stéréo du décodeur (`stereo_dec_state`).
#[derive(Clone, Copy, Default)]
pub(crate) struct SilkStereoState {
    pub(crate) pred_prev_q13: [i16; 2],
    pub(crate) s_mid: [i16; 2],
    pub(crate) s_side: [i16; 2],
}

/// `silk_stereo_decode_pred` : prédicteurs milieu → côté (Q13).
pub(crate) fn stereo_decode_pred(range: &mut OpusRangeDecoder, pred_q13: &mut [i32; 2]) {
    let n = range.decode_icdf(&SILK_STEREO_PRED_JOINT_ICDF, 8) as i32;
    let mut ix = [[0i32; 3]; 2];
    ix[0][2] = div32(n, 5);
    ix[1][2] = n - 5 * ix[0][2];
    for row in &mut ix {
        row[0] = range.decode_icdf(&SILK_UNIFORM3_ICDF, 8) as i32;
        row[1] = range.decode_icdf(&SILK_UNIFORM5_ICDF, 8) as i32;
    }
    for (pred, row) in pred_q13.iter_mut().zip(&mut ix) {
        row[0] += 3 * row[2];
        let index = (row[0].max(0) as usize).min(SILK_STEREO_PRED_QUANT_Q13.len() - 2);
        let low_q13 = i32::from(SILK_STEREO_PRED_QUANT_Q13[index]);
        let step_q13 = smulwb(i32::from(SILK_STEREO_PRED_QUANT_Q13[index + 1]) - low_q13, HALF_SUB_STEP_Q16);
        *pred = smlabb(low_q13, step_q13, 2 * row[1] + 1);
    }
    pred_q13[0] -= pred_q13[1];
}

/// `silk_stereo_decode_mid_only` : vrai si seul le canal milieu est codé.
pub(crate) fn stereo_decode_mid_only(range: &mut OpusRangeDecoder) -> bool {
    range.decode_icdf(&SILK_STEREO_ONLY_CODE_MID_ICDF, 8) != 0
}

/// `silk_stereo_MS_to_LR` : `x1`/`x2` (milieu/côté, 2 échantillons d'historique en tête)
/// deviennent gauche/droite.
pub(crate) fn stereo_ms_to_lr(
    state: &mut SilkStereoState,
    x1: &mut [i16],
    x2: &mut [i16],
    pred_q13: &[i32; 2],
    fs_khz: usize,
    frame_length: usize,
) {
    x1[..2].copy_from_slice(&state.s_mid);
    x2[..2].copy_from_slice(&state.s_side);
    state.s_mid.copy_from_slice(&x1[frame_length..frame_length + 2]);
    state.s_side.copy_from_slice(&x2[frame_length..frame_length + 2]);

    let mut pred0_q13 = i32::from(state.pred_prev_q13[0]);
    let mut pred1_q13 = i32::from(state.pred_prev_q13[1]);
    let interp_len = (STEREO_INTERP_LEN_MS * fs_khz).min(frame_length);
    let denom_q16 = div32(1 << 16, (STEREO_INTERP_LEN_MS * fs_khz) as i32);
    let delta0_q13 = rshift_round(smulbb(pred_q13[0] - i32::from(state.pred_prev_q13[0]), denom_q16), 16);
    let delta1_q13 = rshift_round(smulbb(pred_q13[1] - i32::from(state.pred_prev_q13[1]), denom_q16), 16);
    let side = |x1: &[i16], x2: &[i16], n: usize, p0: i32, p1: i32| -> i16 {
        let mid = (i32::from(x1[n]) + i32::from(x1[n + 2]) + (i32::from(x1[n + 1]) << 1)) << 9;
        let mut sum = smlawb(i32::from(x2[n + 1]) << 8, mid, p0);
        sum = smlawb(sum, i32::from(x1[n + 1]) << 11, p1);
        sat16(rshift_round(sum, 8))
    };
    for n in 0..interp_len {
        pred0_q13 += delta0_q13;
        pred1_q13 += delta1_q13;
        x2[n + 1] = side(x1, x2, n, pred0_q13, pred1_q13);
    }
    pred0_q13 = pred_q13[0];
    pred1_q13 = pred_q13[1];
    for n in interp_len..frame_length {
        x2[n + 1] = side(x1, x2, n, pred0_q13, pred1_q13);
    }
    state.pred_prev_q13 = [pred_q13[0] as i16, pred_q13[1] as i16];

    for n in 1..=frame_length {
        let mid = i32::from(x1[n]);
        let side = i32::from(x2[n]);
        x1[n] = sat16(mid + side);
        x2[n] = sat16(mid - side);
    }
}
