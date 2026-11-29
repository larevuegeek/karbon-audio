//! Masquage des pertes de paquets de SILK (PLC.c) : mise à jour de l'état sur les trames
//! reçues, extrapolation des trames perdues et raccord avec les trames suivantes.

use super::opus_silk_frame::{
    LTP_ORDER, MAX_FRAME_LENGTH, MAX_NB_SUBFR, MAX_SUB_FRAME_LENGTH, SilkChannelState, SilkDecoderControl, TYPE_VOICED,
};
use super::opus_silk_math::{
    add_sat32, bwexpander, div32, inverse32_varq, lpc_analysis_filter, lpc_inverse_pred_gain, lshift_sat32,
    rshift_round, sat16, silk_rand, smlawb, smulbb, smulwb, smulww, sqrt_approx, sum_sqr_shift,
};
use super::opus_silk_nlsf::MAX_LPC_ORDER;

const NB_ATT: usize = 2;
const HARM_ATT_Q15: [i32; NB_ATT] = [32440, 31130];
const PLC_RAND_ATTENUATE_V_Q15: [i32; NB_ATT] = [31130, 26214];
const PLC_RAND_ATTENUATE_UV_Q15: [i32; NB_ATT] = [32440, 29491];
const BWE_COEF_Q16: i32 = 64881; // SILK_FIX_CONST(0.99, 16)
const V_PITCH_GAIN_START_MIN_Q14: i32 = 11469;
const V_PITCH_GAIN_START_MAX_Q14: i32 = 15565;
const MAX_PITCH_LAG_MS: i32 = 18;
const RAND_BUF_SIZE: usize = 128;
const RAND_BUF_MASK: i32 = RAND_BUF_SIZE as i32 - 1;
const LOG2_INV_LPC_GAIN_HIGH_THRES: u32 = 3;
const LOG2_INV_LPC_GAIN_LOW_THRES: u32 = 8;
const PITCH_DRIFT_FAC_Q16: i32 = 655;

/// État du masquage (`silk_PLC_struct`).
#[derive(Clone, Copy)]
pub(crate) struct SilkPlcState {
    pitch_l_q8: i32,
    ltp_coef_q14: [i16; LTP_ORDER],
    prev_lpc_q12: [i16; MAX_LPC_ORDER],
    last_frame_lost: bool,
    rand_seed: i32,
    pub(crate) rand_scale_q14: i16,
    conc_energy: i32,
    conc_energy_shift: i32,
    prev_ltp_scale_q14: i16,
    pub(crate) prev_gain_q16: [i32; 2],
    fs_khz: i32,
    nb_subfr: usize,
    subfr_length: usize,
}

impl SilkPlcState {
    pub(crate) fn new() -> Self {
        Self {
            pitch_l_q8: 0,
            ltp_coef_q14: [0; LTP_ORDER],
            prev_lpc_q12: [0; MAX_LPC_ORDER],
            last_frame_lost: false,
            rand_seed: 0,
            rand_scale_q14: 0,
            conc_energy: 0,
            conc_energy_shift: 0,
            prev_ltp_scale_q14: 0,
            prev_gain_q16: [0; 2],
            fs_khz: 0,
            nb_subfr: 0,
            subfr_length: 0,
        }
    }
}

/// `silk_PLC_Reset`.
pub(crate) fn plc_reset(st: &mut SilkChannelState) {
    st.plc.pitch_l_q8 = (st.frame_length as i32) << 7;
    st.plc.prev_gain_q16 = [1 << 16; 2];
    st.plc.subfr_length = 20;
    st.plc.nb_subfr = 2;
}

/// `silk_PLC` : masque la trame si `lost`, sinon mémorise ses paramètres.
pub(crate) fn plc_process(
    st: &mut SilkChannelState,
    ctrl: &mut SilkDecoderControl,
    frame: &mut [i16],
    lost: bool,
) {
    if st.fs_khz != st.plc.fs_khz {
        plc_reset(st);
        st.plc.fs_khz = st.fs_khz;
    }
    if lost {
        plc_conceal(st, ctrl, frame);
        st.loss_cnt += 1;
    } else {
        plc_update(st, ctrl);
    }
}

/// `silk_PLC_update`.
fn plc_update(st: &mut SilkChannelState, ctrl: &SilkDecoderControl) {
    let nb_subfr = st.nb_subfr;
    let plc = &mut st.plc;
    st.prev_signal_type = i32::from(st.indices.signal_type);
    let mut ltp_gain_q14: i32 = 0;
    if i32::from(st.indices.signal_type) == TYPE_VOICED {
        // Paramètres de la dernière sous-trame contenant une impulsion de hauteur tonale.
        let last_pitch = ctrl.pitch_l[nb_subfr - 1];
        let mut j = 0;
        while (j * st.subfr_length) < last_pitch.max(0) as usize {
            if j == nb_subfr {
                break;
            }
            let base = (nb_subfr - 1 - j) * LTP_ORDER;
            let coefs = &ctrl.ltp_coef_q14[base..base + LTP_ORDER];
            let temp: i32 = coefs.iter().map(|&c| i32::from(c)).sum();
            if temp > ltp_gain_q14 {
                ltp_gain_q14 = temp;
                plc.ltp_coef_q14.copy_from_slice(coefs);
                plc.pitch_l_q8 = ctrl.pitch_l[nb_subfr - 1 - j] << 8;
            }
            j += 1;
        }
        plc.ltp_coef_q14 = [0; LTP_ORDER];
        plc.ltp_coef_q14[LTP_ORDER / 2] = ltp_gain_q14 as i16;

        // Bornes du gain LTP.
        if ltp_gain_q14 < V_PITCH_GAIN_START_MIN_Q14 {
            let scale_q10 = div32(V_PITCH_GAIN_START_MIN_Q14 << 10, ltp_gain_q14.max(1));
            for c in &mut plc.ltp_coef_q14 {
                *c = (smulbb(i32::from(*c), scale_q10) >> 10) as i16;
            }
        } else if ltp_gain_q14 > V_PITCH_GAIN_START_MAX_Q14 {
            let scale_q14 = div32(V_PITCH_GAIN_START_MAX_Q14 << 14, ltp_gain_q14.max(1));
            for c in &mut plc.ltp_coef_q14 {
                *c = (smulbb(i32::from(*c), scale_q14) >> 14) as i16;
            }
        }
    } else {
        plc.pitch_l_q8 = (st.fs_khz * 18) << 8;
        plc.ltp_coef_q14 = [0; LTP_ORDER];
    }
    let order = st.lpc_order;
    plc.prev_lpc_q12[..order].copy_from_slice(&ctrl.pred_coef_q12[1][..order]);
    plc.prev_ltp_scale_q14 = ctrl.ltp_scale_q14 as i16;
    plc.prev_gain_q16 = [ctrl.gains_q16[nb_subfr - 2], ctrl.gains_q16[nb_subfr - 1]];
    plc.subfr_length = st.subfr_length;
    plc.nb_subfr = nb_subfr;
}

/// `silk_PLC_conceal` : extrapole une trame perdue.
fn plc_conceal(st: &mut SilkChannelState, ctrl: &mut SilkDecoderControl, frame: &mut [i16]) {
    let mut exc_buf = [0i16; 2 * MAX_SUB_FRAME_LENGTH];
    let mut s_ltp = [0i16; MAX_FRAME_LENGTH];
    let mut s_ltp_q14 = [0i32; 2 * MAX_FRAME_LENGTH];
    let order = st.lpc_order;
    let ltp_mem_length = st.ltp_mem_length;
    let frame_length = st.frame_length;

    let prev_gain_q10 = [st.plc.prev_gain_q16[0] >> 6, st.plc.prev_gain_q16[1] >> 6];
    if st.first_frame_after_reset {
        st.plc.prev_lpc_q12 = [0; MAX_LPC_ORDER];
    }

    // Excitation de deux sous-trames, mise à l'échelle. Comme libopus actuel, elles sont
    // repérées avec la taille de trame courante (la RFC utilisait celle de la mise à jour).
    let energy_subfr = st.subfr_length.min(MAX_SUB_FRAME_LENGTH);
    let energy_nb_subfr = st.nb_subfr.clamp(2, MAX_NB_SUBFR);
    for k in 0..2 {
        for i in 0..energy_subfr {
            let src = st.exc_q14[i + (k + energy_nb_subfr - 2) * energy_subfr];
            exc_buf[k * energy_subfr + i] = sat16(smulww(src, prev_gain_q10[k]) >> 8);
        }
    }
    // Bruit tiré de la sous-trame la moins énergique.
    let (energy1, shift1) = sum_sqr_shift(&exc_buf[..energy_subfr]);
    let (energy2, shift2) = sum_sqr_shift(&exc_buf[energy_subfr..2 * energy_subfr]);
    let plc_subfr = st.plc.subfr_length.min(MAX_SUB_FRAME_LENGTH);
    let plc_nb_subfr = st.plc.nb_subfr.clamp(2, MAX_NB_SUBFR);
    let rand_start = if (energy1 >> shift2) < (energy2 >> shift1) {
        ((plc_nb_subfr - 1) * plc_subfr).saturating_sub(RAND_BUF_SIZE)
    } else {
        (plc_nb_subfr * plc_subfr).saturating_sub(RAND_BUF_SIZE)
    };

    let mut b_q14 = st.plc.ltp_coef_q14;
    let mut rand_scale_q14 = st.plc.rand_scale_q14;
    let att = (st.loss_cnt.max(0) as usize).min(NB_ATT - 1);
    let harm_gain_q15 = HARM_ATT_Q15[att];
    let mut rand_gain_q15 =
        if st.prev_signal_type == TYPE_VOICED { PLC_RAND_ATTENUATE_V_Q15[att] } else { PLC_RAND_ATTENUATE_UV_Q15[att] };

    // Expansion de bande des derniers coefficients LPC.
    bwexpander(&mut st.plc.prev_lpc_q12[..order], BWE_COEF_Q16);
    let a_q12 = st.plc.prev_lpc_q12;

    if st.loss_cnt == 0 {
        rand_scale_q14 = 1 << 14;
        if st.prev_signal_type == TYPE_VOICED {
            for &b in &b_q14 {
                rand_scale_q14 = rand_scale_q14.wrapping_sub(b);
            }
            rand_scale_q14 = rand_scale_q14.max(3277);
            rand_scale_q14 = (smulbb(i32::from(rand_scale_q14), i32::from(st.plc.prev_ltp_scale_q14)) >> 14) as i16;
        } else {
            // Moins de bruit pour les trames non voisées à fort gain LPC.
            let inv_gain_q30 = lpc_inverse_pred_gain(&a_q12[..order]);
            let mut down_scale_q30 = ((1 << 30) >> LOG2_INV_LPC_GAIN_HIGH_THRES).min(inv_gain_q30);
            down_scale_q30 = ((1 << 30) >> LOG2_INV_LPC_GAIN_LOW_THRES).max(down_scale_q30);
            down_scale_q30 <<= LOG2_INV_LPC_GAIN_HIGH_THRES;
            rand_gain_q15 = smulwb(down_scale_q30, rand_gain_q15) >> 14;
        }
    }

    let mut rand_seed = st.plc.rand_seed;
    let max_lag = (ltp_mem_length as i32 - order as i32 - (LTP_ORDER / 2) as i32).max(LTP_ORDER as i32);
    let mut lag = rshift_round(st.plc.pitch_l_q8, 8).clamp(LTP_ORDER as i32, max_lag) as usize;
    let mut s_ltp_buf_idx = ltp_mem_length;

    // Re-blanchiment de la mémoire LTP.
    let idx = ltp_mem_length - lag - order - LTP_ORDER / 2;
    lpc_analysis_filter(&mut s_ltp[idx..ltp_mem_length], &st.out_buf[idx..ltp_mem_length], &a_q12, order);
    let inv_gain_q30 = inverse32_varq(st.plc.prev_gain_q16[1], 46).min(i32::MAX >> 1);
    for i in idx + order..ltp_mem_length {
        s_ltp_q14[i] = smulwb(inv_gain_q30, i32::from(s_ltp[i]));
    }

    // Synthèse LTP.
    let rand_buf = &st.exc_q14[rand_start..rand_start + RAND_BUF_SIZE];
    let lag_limit_q8 = (MAX_PITCH_LAG_MS * st.fs_khz) << 8;
    for _ in 0..st.nb_subfr {
        let b: [i32; LTP_ORDER] = b_q14.map(i32::from);
        let pred_start = s_ltp_buf_idx + LTP_ORDER / 2 - lag;
        for i in 0..st.subfr_length {
            let taps = &s_ltp_q14[pred_start + i + 1 - LTP_ORDER..=pred_start + i];
            let mut ltp_pred_q12: i32 = 2;
            for (j, &coef) in b.iter().enumerate() {
                ltp_pred_q12 = smlawb(ltp_pred_q12, taps[LTP_ORDER - 1 - j], coef);
            }
            rand_seed = silk_rand(rand_seed);
            let r = ((rand_seed >> 25) & RAND_BUF_MASK) as usize;
            s_ltp_q14[s_ltp_buf_idx] = smlawb(ltp_pred_q12, rand_buf[r], i32::from(rand_scale_q14)).wrapping_shl(2);
            s_ltp_buf_idx += 1;
        }
        // Atténuation progressive du gain LTP et du bruit.
        for c in &mut b_q14 {
            *c = (smulbb(harm_gain_q15, i32::from(*c)) >> 15) as i16;
        }
        rand_scale_q14 = (smulbb(i32::from(rand_scale_q14), rand_gain_q15) >> 15) as i16;
        // Lente dérive de la hauteur tonale.
        st.plc.pitch_l_q8 = smlawb(st.plc.pitch_l_q8, st.plc.pitch_l_q8, PITCH_DRIFT_FAC_Q16);
        st.plc.pitch_l_q8 = st.plc.pitch_l_q8.min(lag_limit_q8);
        lag = rshift_round(st.plc.pitch_l_q8, 8).clamp(LTP_ORDER as i32, max_lag) as usize;
    }

    // Synthèse LPC.
    let lpc_start = ltp_mem_length - MAX_LPC_ORDER;
    s_ltp_q14[lpc_start..ltp_mem_length].copy_from_slice(&st.slpc_q14_buf);
    let a: [i32; MAX_LPC_ORDER] = a_q12.map(i32::from);
    for i in 0..frame_length {
        let hist = &s_ltp_q14[lpc_start + i..lpc_start + i + MAX_LPC_ORDER];
        let mut lpc_pred_q10 = (order >> 1) as i32;
        for j in 0..order {
            lpc_pred_q10 = smlawb(lpc_pred_q10, hist[MAX_LPC_ORDER - 1 - j], a[j]);
        }
        let pos = lpc_start + MAX_LPC_ORDER + i;
        let value = add_sat32(s_ltp_q14[pos], lshift_sat32(lpc_pred_q10, 4));
        s_ltp_q14[pos] = value;
        frame[i] = sat16(rshift_round(smulww(value, prev_gain_q10[1]), 8));
    }
    st.slpc_q14_buf.copy_from_slice(&s_ltp_q14[lpc_start + frame_length..lpc_start + frame_length + MAX_LPC_ORDER]);

    st.plc.ltp_coef_q14 = b_q14;
    st.plc.rand_seed = rand_seed;
    st.plc.rand_scale_q14 = rand_scale_q14;
    ctrl.pitch_l = [lag as i32; MAX_NB_SUBFR];
}

/// `silk_PLC_glue_frames` : raccorde en énergie une trame reçue après des pertes.
pub(crate) fn plc_glue_frames(st: &mut SilkChannelState, frame: &mut [i16]) {
    let plc = &mut st.plc;
    if st.loss_cnt != 0 {
        (plc.conc_energy, plc.conc_energy_shift) = sum_sqr_shift(frame);
        plc.last_frame_lost = true;
        return;
    }
    if plc.last_frame_lost {
        let (mut energy, energy_shift) = sum_sqr_shift(frame);
        if energy_shift > plc.conc_energy_shift {
            plc.conc_energy >>= (energy_shift - plc.conc_energy_shift).min(31);
        } else if energy_shift < plc.conc_energy_shift {
            energy >>= (plc.conc_energy_shift - energy_shift).min(31);
        }
        if energy > plc.conc_energy {
            let lz = (plc.conc_energy as u32).leading_zeros() as i32 - 1;
            plc.conc_energy = plc.conc_energy.wrapping_shl(lz.max(0) as u32);
            energy >>= (24 - lz).max(0);
            let frac_q24 = div32(plc.conc_energy, energy.max(1));
            let mut gain_q16 = sqrt_approx(frac_q24) << 4;
            let length = frame.len() as i32;
            let slope_q16 = div32((1 << 16) - gain_q16, length) << 2;
            for v in frame.iter_mut() {
                *v = smulwb(gain_q16, i32::from(*v)) as i16;
                gain_q16 += slope_q16;
                if gain_q16 > 1 << 16 {
                    break;
                }
            }
        }
    }
    plc.last_frame_lost = false;
}
