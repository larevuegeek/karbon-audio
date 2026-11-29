//! Génération de bruit de confort de SILK (CNG.c) : estimation pendant les trames sans
//! activité vocale, synthèse pendant les pertes. Version de libopus actuel (gain dérivé du
//! masquage, synthèse en Q14) : la référence de la RFC 6716 calculait ce bruit autrement.

use super::opus_silk_frame::{MAX_FRAME_LENGTH, SilkChannelState, SilkDecoderControl, TYPE_NO_VOICE_ACTIVITY};
use super::opus_silk_math::{
    add_sat32, div32, lshift_sat32, rshift_round, sat16, silk_rand, smlawb, smulwb, smulww, sqrt_approx,
};
use super::opus_silk_nlsf::{MAX_LPC_ORDER, nlsf2a};

const CNG_BUF_MASK_MAX: usize = 255;
const CNG_GAIN_SMTH_Q16: i32 = 4634;
/// -3 dB : le gain lissé suit plus vite une baisse.
const CNG_GAIN_SMTH_THRESHOLD_Q16: i32 = 46396;
const CNG_NLSF_SMTH_Q16: i32 = 16348;

/// État du bruit de confort (`silk_CNG_struct`).
#[derive(Clone, Copy)]
pub(crate) struct SilkCngState {
    exc_buf_q14: [i32; MAX_FRAME_LENGTH],
    smth_nlsf_q15: [i16; MAX_LPC_ORDER],
    synth_state: [i32; MAX_LPC_ORDER],
    smth_gain_q16: i32,
    rand_seed: i32,
    fs_khz: i32,
}

impl SilkCngState {
    pub(crate) fn new() -> Self {
        Self {
            exc_buf_q14: [0; MAX_FRAME_LENGTH],
            smth_nlsf_q15: [0; MAX_LPC_ORDER],
            synth_state: [0; MAX_LPC_ORDER],
            smth_gain_q16: 0,
            rand_seed: 0,
            fs_khz: 0,
        }
    }
}

/// `silk_SMULTT` : produit des moitiés hautes.
#[inline(always)]
fn smultt(a: i32, b: i32) -> i32 {
    (a >> 16).wrapping_mul(b >> 16)
}

/// `silk_CNG_Reset`.
pub(crate) fn cng_reset(st: &mut SilkChannelState) {
    let order = st.lpc_order;
    let step = div32(i32::from(i16::MAX), order as i32 + 1);
    let mut acc = 0;
    for v in &mut st.cng.smth_nlsf_q15[..order] {
        acc += step;
        *v = acc as i16;
    }
    st.cng.smth_gain_q16 = 0;
    st.cng.rand_seed = 3_176_576;
}

/// `silk_CNG` : met à jour l'estimation du bruit et l'ajoute à `frame` en cas de perte.
pub(crate) fn cng_apply(st: &mut SilkChannelState, ctrl: &SilkDecoderControl, frame: &mut [i16]) {
    if st.fs_khz != st.cng.fs_khz {
        cng_reset(st);
        st.cng.fs_khz = st.fs_khz;
    }
    let order = st.lpc_order;
    let cng = &mut st.cng;
    if st.loss_cnt == 0 && st.prev_signal_type == TYPE_NO_VOICE_ACTIVITY {
        // Lissage des NLSF.
        for i in 0..order {
            let diff = i32::from(st.prev_nlsf_q15[i]) - i32::from(cng.smth_nlsf_q15[i]);
            cng.smth_nlsf_q15[i] = (i32::from(cng.smth_nlsf_q15[i]) + smulwb(diff, CNG_NLSF_SMTH_Q16)) as i16;
        }
        // Excitation de la sous-trame au gain maximal.
        let mut max_gain_q16 = 0;
        let mut subfr = 0;
        for (i, &gain) in ctrl.gains_q16[..st.nb_subfr].iter().enumerate() {
            if gain > max_gain_q16 {
                max_gain_q16 = gain;
                subfr = i;
            }
        }
        let sl = st.subfr_length;
        let moved = (st.nb_subfr.saturating_sub(1) * sl).min(MAX_FRAME_LENGTH - sl);
        cng.exc_buf_q14.copy_within(0..moved, sl);
        cng.exc_buf_q14[..sl].copy_from_slice(&st.exc_q14[subfr * sl..(subfr + 1) * sl]);
        // Lissage des gains.
        for &gain in &ctrl.gains_q16[..st.nb_subfr] {
            cng.smth_gain_q16 += smulwb(gain.wrapping_sub(cng.smth_gain_q16), CNG_GAIN_SMTH_Q16);
            if smulww(cng.smth_gain_q16, CNG_GAIN_SMTH_THRESHOLD_Q16) > gain {
                cng.smth_gain_q16 = gain;
            }
        }
    }

    if st.loss_cnt != 0 {
        let length = frame.len();
        let mut sig_q14 = [0i32; MAX_FRAME_LENGTH + MAX_LPC_ORDER];

        // Gain : énergie lissée du bruit moins celle du masquage.
        let mut gain_q16 = smulww(i32::from(st.plc.rand_scale_q14), st.plc.prev_gain_q16[1]);
        if gain_q16 >= 1 << 21 || cng.smth_gain_q16 > 1 << 23 {
            gain_q16 = smultt(gain_q16, gain_q16);
            gain_q16 = smultt(cng.smth_gain_q16, cng.smth_gain_q16).wrapping_sub(gain_q16.wrapping_shl(5));
            gain_q16 = sqrt_approx(gain_q16).wrapping_shl(16);
        } else {
            gain_q16 = smulww(gain_q16, gain_q16);
            gain_q16 = smulww(cng.smth_gain_q16, cng.smth_gain_q16).wrapping_sub(gain_q16.wrapping_shl(5));
            gain_q16 = sqrt_approx(gain_q16).wrapping_shl(8);
        }
        let gain_q10 = gain_q16 >> 6;

        // Excitation : échantillons tirés au hasard dans le tampon (silk_CNG_exc).
        let mut exc_mask = CNG_BUF_MASK_MAX;
        while exc_mask > length {
            exc_mask >>= 1;
        }
        let mut seed = cng.rand_seed;
        for v in &mut sig_q14[MAX_LPC_ORDER..MAX_LPC_ORDER + length] {
            seed = silk_rand(seed);
            let idx = ((seed >> 24) as usize) & exc_mask;
            *v = cng.exc_buf_q14[idx];
        }
        cng.rand_seed = seed;

        let mut a_q12 = [0i16; MAX_LPC_ORDER];
        nlsf2a(&mut a_q12[..order], &cng.smth_nlsf_q15[..order]);
        let a: [i32; MAX_LPC_ORDER] = a_q12.map(i32::from);

        // Synthèse LPC puis mise à l'échelle et addition au signal.
        sig_q14[..MAX_LPC_ORDER].copy_from_slice(&cng.synth_state);
        for i in 0..length {
            let hist = &sig_q14[i..i + MAX_LPC_ORDER];
            let mut lpc_pred_q10 = (order >> 1) as i32;
            for j in 0..order {
                lpc_pred_q10 = smlawb(lpc_pred_q10, hist[MAX_LPC_ORDER - 1 - j], a[j]);
            }
            let pos = MAX_LPC_ORDER + i;
            sig_q14[pos] = add_sat32(sig_q14[pos], lshift_sat32(lpc_pred_q10, 4));
            let noise = sat16(rshift_round(smulww(sig_q14[pos], gain_q10), 8));
            frame[i] = sat16(i32::from(frame[i]) + i32::from(noise));
        }
        cng.synth_state.copy_from_slice(&sig_q14[length..length + MAX_LPC_ORDER]);
    } else {
        cng.synth_state[..order].fill(0);
    }
}
