//! État d'un canal SILK et décodage d'une trame : paramètres, excitation, synthèse LTP + LPC
//! (RFC 6716, 4.2.7.6 à 4.2.7.9 ; decode_frame.c, decode_parameters.c, decode_core.c).

use super::opus_range_decoder::OpusRangeDecoder;
use super::opus_silk_cng::{SilkCngState, cng_apply, cng_reset};
use super::opus_silk_indices::{SilkIndices, decode_indices, decode_pulses};
use super::opus_silk_math::{
    add_sat32, bwexpander, div32_varq, inverse32_varq, log2lin, lpc_analysis_filter, lshift_sat32, rshift_round, sat16,
    silk_rand, smlawb, smulwb, smulww,
};
use super::opus_silk_nlsf::{MAX_LPC_ORDER, nlsf_decode, nlsf2a};
use super::opus_silk_plc::{SilkPlcState, plc_glue_frames, plc_process, plc_reset};
use super::opus_silk_resampler::SilkResampler;
use super::opus_silk_tables::*;

pub(crate) const MAX_NB_SUBFR: usize = 4;
pub(crate) const MAX_FS_KHZ: usize = 16;
pub(crate) const MAX_SUB_FRAME_LENGTH: usize = 5 * MAX_FS_KHZ;
pub(crate) const MAX_FRAME_LENGTH: usize = 20 * MAX_FS_KHZ;
pub(crate) const LTP_ORDER: usize = 5;
pub(crate) const MAX_FRAMES_PER_PACKET: usize = 3;
pub(crate) const TYPE_NO_VOICE_ACTIVITY: i32 = 0;
pub(crate) const TYPE_VOICED: i32 = 2;
pub(crate) const CODE_INDEPENDENTLY: i32 = 0;
pub(crate) const CODE_INDEPENDENTLY_NO_LTP_SCALING: i32 = 1;
pub(crate) const CODE_CONDITIONALLY: i32 = 2;
pub(crate) const FLAG_DECODE_NORMAL: u8 = 0;
pub(crate) const FLAG_PACKET_LOST: u8 = 1;
pub(crate) const FLAG_DECODE_LBRR: u8 = 2;
const OUT_BUF_LENGTH: usize = MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH;
const BWE_AFTER_LOSS_Q16: i32 = 63570;
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;
const GAIN_OFFSET: i32 = (2 * 128) / 6 + 16 * 128;
const GAIN_INV_SCALE_Q16: i32 = (65536 * (((88 - 2) * 128) / 6)) / (64 - 1);

/// Paramètres décodés d'une trame (`silk_decoder_control`).
#[derive(Clone, Copy, Default)]
pub(crate) struct SilkDecoderControl {
    pub(crate) pitch_l: [i32; MAX_NB_SUBFR],
    pub(crate) gains_q16: [i32; MAX_NB_SUBFR],
    pub(crate) pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub(crate) ltp_coef_q14: [i16; LTP_ORDER * MAX_NB_SUBFR],
    pub(crate) ltp_scale_q14: i32,
}

/// État d'un canal (`silk_decoder_state`).
pub(crate) struct SilkChannelState {
    pub(crate) prev_gain_q16: i32,
    pub(crate) exc_q14: [i32; MAX_FRAME_LENGTH],
    pub(crate) slpc_q14_buf: [i32; MAX_LPC_ORDER],
    pub(crate) out_buf: [i16; OUT_BUF_LENGTH],
    pub(crate) lag_prev: i32,
    pub(crate) last_gain_index: i8,
    pub(crate) fs_khz: i32,
    pub(crate) fs_api_hz: i32,
    pub(crate) nb_subfr: usize,
    pub(crate) frame_length: usize,
    pub(crate) subfr_length: usize,
    pub(crate) ltp_mem_length: usize,
    pub(crate) lpc_order: usize,
    pub(crate) prev_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub(crate) first_frame_after_reset: bool,
    pub(crate) pitch_lag_low_bits_icdf: &'static [u8],
    pub(crate) pitch_contour_icdf: &'static [u8],
    pub(crate) n_frames_decoded: usize,
    pub(crate) n_frames_per_packet: usize,
    pub(crate) ec_prev_signal_type: i32,
    pub(crate) ec_prev_lag_index: i16,
    pub(crate) vad_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub(crate) lbrr_flag: bool,
    pub(crate) lbrr_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub(crate) resampler: SilkResampler,
    pub(crate) nlsf_cb: &'static SilkNlsfCodebook,
    pub(crate) indices: SilkIndices,
    pub(crate) cng: SilkCngState,
    pub(crate) loss_cnt: i32,
    pub(crate) prev_signal_type: i32,
    pub(crate) plc: SilkPlcState,
}

impl SilkChannelState {
    /// État remis à zéro puis initialisé (`silk_init_decoder`).
    pub(crate) fn new() -> Self {
        let mut state = Self {
            prev_gain_q16: 0,
            exc_q14: [0; MAX_FRAME_LENGTH],
            slpc_q14_buf: [0; MAX_LPC_ORDER],
            out_buf: [0; OUT_BUF_LENGTH],
            lag_prev: 0,
            last_gain_index: 0,
            fs_khz: 0,
            fs_api_hz: 0,
            nb_subfr: 0,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            lpc_order: 0,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: false,
            pitch_lag_low_bits_icdf: &SILK_UNIFORM4_ICDF,
            pitch_contour_icdf: &SILK_PITCH_CONTOUR_NB_ICDF,
            n_frames_decoded: 0,
            n_frames_per_packet: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            vad_flags: [false; MAX_FRAMES_PER_PACKET],
            lbrr_flag: false,
            lbrr_flags: [false; MAX_FRAMES_PER_PACKET],
            resampler: SilkResampler::new(),
            nlsf_cb: &SILK_NLSF_CB_NB_MB,
            indices: SilkIndices::default(),
            cng: SilkCngState::new(),
            loss_cnt: 0,
            prev_signal_type: 0,
            plc: SilkPlcState::new(),
        };
        state.init();
        state
    }

    /// `silk_init_decoder` : remise à zéro complète.
    pub(crate) fn init(&mut self) {
        self.prev_gain_q16 = 0;
        self.exc_q14 = [0; MAX_FRAME_LENGTH];
        self.slpc_q14_buf = [0; MAX_LPC_ORDER];
        self.out_buf = [0; OUT_BUF_LENGTH];
        self.lag_prev = 0;
        self.last_gain_index = 0;
        self.fs_khz = 0;
        self.fs_api_hz = 0;
        self.nb_subfr = 0;
        self.frame_length = 0;
        self.subfr_length = 0;
        self.ltp_mem_length = 0;
        self.lpc_order = 0;
        self.prev_nlsf_q15 = [0; MAX_LPC_ORDER];
        self.pitch_lag_low_bits_icdf = &SILK_UNIFORM4_ICDF;
        self.pitch_contour_icdf = &SILK_PITCH_CONTOUR_NB_ICDF;
        self.n_frames_decoded = 0;
        self.n_frames_per_packet = 0;
        self.ec_prev_signal_type = 0;
        self.ec_prev_lag_index = 0;
        self.vad_flags = [false; MAX_FRAMES_PER_PACKET];
        self.lbrr_flag = false;
        self.lbrr_flags = [false; MAX_FRAMES_PER_PACKET];
        self.resampler.clear();
        self.nlsf_cb = &SILK_NLSF_CB_NB_MB;
        self.indices = SilkIndices::default();
        self.cng = SilkCngState::new();
        self.loss_cnt = 0;
        self.prev_signal_type = 0;
        self.plc = SilkPlcState::new();

        self.first_frame_after_reset = true;
        self.prev_gain_q16 = 65536;
        cng_reset(self);
        plc_reset(self);
    }

    /// `silk_decoder_set_fs` : fréquence interne (8, 12 ou 16 kHz) et fréquence de sortie.
    pub(crate) fn set_fs(&mut self, fs_khz: i32, fs_api_hz: i32) {
        self.subfr_length = 5 * fs_khz as usize;
        let frame_length = self.nb_subfr * self.subfr_length;
        if self.fs_khz != fs_khz || self.fs_api_hz != fs_api_hz {
            self.resampler.init(fs_khz * 1000, fs_api_hz);
            self.fs_api_hz = fs_api_hz;
        }
        if self.fs_khz != fs_khz || frame_length != self.frame_length {
            self.pitch_contour_icdf = match (fs_khz == 8, self.nb_subfr == MAX_NB_SUBFR) {
                (true, true) => &SILK_PITCH_CONTOUR_NB_ICDF,
                (true, false) => &SILK_PITCH_CONTOUR_10_MS_NB_ICDF,
                (false, true) => &SILK_PITCH_CONTOUR_ICDF,
                (false, false) => &SILK_PITCH_CONTOUR_10_MS_ICDF,
            };
            if self.fs_khz != fs_khz {
                self.ltp_mem_length = 20 * fs_khz as usize;
                if fs_khz == 16 {
                    self.lpc_order = 16;
                    self.nlsf_cb = &SILK_NLSF_CB_WB;
                    self.pitch_lag_low_bits_icdf = &SILK_UNIFORM8_ICDF;
                } else {
                    self.lpc_order = 10;
                    self.nlsf_cb = &SILK_NLSF_CB_NB_MB;
                    self.pitch_lag_low_bits_icdf = if fs_khz == 12 { &SILK_UNIFORM6_ICDF } else { &SILK_UNIFORM4_ICDF };
                }
                self.first_frame_after_reset = true;
                self.lag_prev = 100;
                self.last_gain_index = 10;
                self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
                self.out_buf = [0; OUT_BUF_LENGTH];
                self.slpc_q14_buf = [0; MAX_LPC_ORDER];
            }
            self.fs_khz = fs_khz;
            self.frame_length = frame_length;
        }
    }

    /// Bornes de la hauteur tonale valides pour la fréquence courante.
    #[inline]
    fn lag_bounds(&self) -> (i32, i32) {
        let max = self.ltp_mem_length as i32 - self.lpc_order as i32 - (LTP_ORDER / 2) as i32;
        ((LTP_ORDER / 2) as i32 + 1, max.max((LTP_ORDER / 2) as i32 + 1))
    }
}

/// `silk_decode_frame` : décode (ou masque) une trame dans `out` ; rend sa longueur.
pub(crate) fn decode_frame(
    st: &mut SilkChannelState,
    range: &mut OpusRangeDecoder,
    out: &mut [i16],
    lost_flag: u8,
    cond_coding: i32,
    pulses: &mut [i32; MAX_FRAME_LENGTH],
) -> usize {
    let length = st.frame_length;
    let out = &mut out[..length];
    let mut ctrl = SilkDecoderControl::default();
    let lbrr_present = st.lbrr_flags.get(st.n_frames_decoded).copied().unwrap_or(false);
    if lost_flag == FLAG_DECODE_NORMAL || (lost_flag == FLAG_DECODE_LBRR && lbrr_present) {
        decode_indices(st, range, st.n_frames_decoded, lost_flag != FLAG_DECODE_NORMAL, cond_coding);
        decode_pulses(
            range,
            pulses,
            i32::from(st.indices.signal_type),
            i32::from(st.indices.quant_offset_type),
            st.frame_length,
        );
        decode_parameters(st, &mut ctrl, cond_coding);
        decode_core(st, &mut ctrl, out, pulses);
        plc_process(st, &mut ctrl, out, false);
        st.loss_cnt = 0;
        st.prev_signal_type = i32::from(st.indices.signal_type);
        st.first_frame_after_reset = false;
    } else {
        plc_process(st, &mut ctrl, out, true);
    }

    // Mise à jour du tampon de sortie (mémoire LTP).
    let mv_len = st.ltp_mem_length.saturating_sub(st.frame_length);
    st.out_buf.copy_within(st.frame_length..st.frame_length + mv_len, 0);
    st.out_buf[mv_len..mv_len + st.frame_length].copy_from_slice(out);

    cng_apply(st, &ctrl, out);
    plc_glue_frames(st, out);
    st.lag_prev = ctrl.pitch_l[st.nb_subfr.saturating_sub(1).min(MAX_NB_SUBFR - 1)];
    length
}

/// `silk_decode_parameters` : gains, LPC, hauteur tonale et coefficients LTP.
fn decode_parameters(st: &mut SilkChannelState, ctrl: &mut SilkDecoderControl, cond_coding: i32) {
    let nb_subfr = st.nb_subfr;
    gains_dequant(
        &mut ctrl.gains_q16,
        &st.indices.gains_indices,
        &mut st.last_gain_index,
        cond_coding == CODE_CONDITIONALLY,
        nb_subfr,
    );

    let order = st.lpc_order;
    let mut nlsf_q15 = [0i16; MAX_LPC_ORDER];
    nlsf_decode(&mut nlsf_q15, &st.indices.nlsf_indices, st.nlsf_cb);
    nlsf2a(&mut ctrl.pred_coef_q12[1][..order], &nlsf_q15[..order]);
    if st.first_frame_after_reset {
        st.indices.nlsf_interp_coef_q2 = 4;
    }
    let interp = i32::from(st.indices.nlsf_interp_coef_q2);
    if interp < 4 {
        let mut nlsf0_q15 = [0i16; MAX_LPC_ORDER];
        for i in 0..order {
            let prev = i32::from(st.prev_nlsf_q15[i]);
            nlsf0_q15[i] = (prev + ((interp * (i32::from(nlsf_q15[i]) - prev)) >> 2)) as i16;
        }
        nlsf2a(&mut ctrl.pred_coef_q12[0][..order], &nlsf0_q15[..order]);
    } else {
        ctrl.pred_coef_q12[0] = ctrl.pred_coef_q12[1];
    }
    st.prev_nlsf_q15[..order].copy_from_slice(&nlsf_q15[..order]);
    if st.loss_cnt != 0 {
        bwexpander(&mut ctrl.pred_coef_q12[0][..order], BWE_AFTER_LOSS_Q16);
        bwexpander(&mut ctrl.pred_coef_q12[1][..order], BWE_AFTER_LOSS_Q16);
    }

    if i32::from(st.indices.signal_type) == TYPE_VOICED {
        decode_pitch(st.indices.lag_index, st.indices.contour_index, &mut ctrl.pitch_l, st.fs_khz, nb_subfr);
        let codebook: &[[i8; 5]] = match st.indices.per_index {
            0 => &SILK_LTP_GAIN_VQ_0,
            1 => &SILK_LTP_GAIN_VQ_1,
            _ => &SILK_LTP_GAIN_VQ_2,
        };
        for k in 0..nb_subfr {
            let row = &codebook[(st.indices.ltp_index[k].max(0) as usize).min(codebook.len() - 1)];
            for i in 0..LTP_ORDER {
                ctrl.ltp_coef_q14[k * LTP_ORDER + i] = (i32::from(row[i]) << 7) as i16;
            }
        }
        ctrl.ltp_scale_q14 = i32::from(SILK_LTPSCALES_TABLE_Q14[(st.indices.ltp_scale_index.max(0) as usize).min(2)]);
    } else {
        ctrl.pitch_l[..nb_subfr].fill(0);
        ctrl.ltp_coef_q14[..LTP_ORDER * nb_subfr].fill(0);
        st.indices.per_index = 0;
        ctrl.ltp_scale_q14 = 0;
    }
}

/// `silk_gains_dequant` : gains linéaires (Q16) à partir des indices.
fn gains_dequant(
    gains_q16: &mut [i32; MAX_NB_SUBFR],
    ind: &[i8; MAX_NB_SUBFR],
    prev_ind: &mut i8,
    conditional: bool,
    nb_subfr: usize,
) {
    let mut prev = i32::from(*prev_ind);
    for k in 0..nb_subfr {
        if k == 0 && !conditional {
            prev = i32::from(ind[k]).max(prev - 16);
        } else {
            let ind_tmp = i32::from(ind[k]) - 4;
            let threshold = 2 * 36 - 64 + prev;
            if ind_tmp > threshold {
                prev += (ind_tmp << 1) - threshold;
            } else {
                prev += ind_tmp;
            }
        }
        prev = i32::from(prev as i8).clamp(0, 63);
        gains_q16[k] = log2lin((smulwb(GAIN_INV_SCALE_Q16, prev) + GAIN_OFFSET).min(3967));
    }
    *prev_ind = prev as i8;
}

/// `silk_decode_pitch` : retards de hauteur tonale par sous-trame.
fn decode_pitch(lag_index: i16, contour_index: i8, pitch_lags: &mut [i32; MAX_NB_SUBFR], fs_khz: i32, nb_subfr: usize) {
    let min_lag = 2 * fs_khz;
    let max_lag = 18 * fs_khz;
    let lag = min_lag + i32::from(lag_index);
    let contour = contour_index.max(0) as usize;
    for k in 0..nb_subfr {
        let offset = match (fs_khz == 8, nb_subfr == MAX_NB_SUBFR) {
            (true, true) => SILK_CB_LAGS_STAGE2[k][contour.min(10)],
            (true, false) => SILK_CB_LAGS_STAGE2_10_MS[k & 1][contour.min(2)],
            (false, true) => SILK_CB_LAGS_STAGE3[k][contour.min(33)],
            (false, false) => SILK_CB_LAGS_STAGE3_10_MS[k & 1][contour.min(11)],
        };
        pitch_lags[k] = (lag + i32::from(offset)).clamp(min_lag, max_lag.max(min_lag));
    }
}

/// `silk_decode_core` : synthèse inverse du NSQ (excitation, LTP puis LPC).
fn decode_core(
    st: &mut SilkChannelState,
    ctrl: &mut SilkDecoderControl,
    xq: &mut [i16],
    pulses: &[i32; MAX_FRAME_LENGTH],
) {
    let mut s_ltp = [0i16; MAX_FRAME_LENGTH];
    let mut s_ltp_q15 = [0i32; 2 * MAX_FRAME_LENGTH];
    let mut res_q14 = [0i32; MAX_SUB_FRAME_LENGTH];
    let mut s_lpc_q14 = [0i32; MAX_SUB_FRAME_LENGTH + MAX_LPC_ORDER];

    let signal_type_frame = i32::from(st.indices.signal_type);
    let offset_q10 = i32::from(
        SILK_QUANTIZATION_OFFSETS_Q10[(signal_type_frame >> 1) as usize & 1][st.indices.quant_offset_type as usize & 1],
    );
    let nlsf_interpolation = st.indices.nlsf_interp_coef_q2 < 4;
    let frame_length = st.frame_length;
    let subfr_length = st.subfr_length;
    let ltp_mem_length = st.ltp_mem_length;
    let order = st.lpc_order;

    // Excitation : impulsions, décalage de quantification et signe pseudo-aléatoire.
    let mut rand_seed = i32::from(st.indices.seed);
    for i in 0..frame_length {
        rand_seed = silk_rand(rand_seed);
        let mut exc = pulses[i] << 14;
        if exc > 0 {
            exc -= QUANT_LEVEL_ADJUST_Q10 << 4;
        } else if exc < 0 {
            exc += QUANT_LEVEL_ADJUST_Q10 << 4;
        }
        exc += offset_q10 << 4;
        if rand_seed < 0 {
            exc = -exc;
        }
        st.exc_q14[i] = exc;
        rand_seed = rand_seed.wrapping_add(pulses[i]);
    }

    s_lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&st.slpc_q14_buf);
    let mut s_ltp_buf_idx = ltp_mem_length;
    let (lag_min, lag_max) = st.lag_bounds();
    let mut lag: usize = 0;
    for k in 0..st.nb_subfr {
        let a_q12 = ctrl.pred_coef_q12[k >> 1];
        let mut b_q14 = [0i16; LTP_ORDER];
        b_q14.copy_from_slice(&ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER]);
        let mut signal_type = signal_type_frame;
        let gain_q16 = ctrl.gains_q16[k];
        let gain_q10 = gain_q16 >> 6;
        let mut inv_gain_q31 = inverse32_varq(gain_q16, 47);

        // Ajustement de l'état court terme au changement de gain.
        let gain_adj_q16 = if gain_q16 != st.prev_gain_q16 {
            let adj = div32_varq(st.prev_gain_q16, gain_q16, 16);
            for v in &mut s_lpc_q14[..MAX_LPC_ORDER] {
                *v = smulww(adj, *v);
            }
            adj
        } else {
            1 << 16
        };
        st.prev_gain_q16 = gain_q16;

        // Évite une transition abrupte entre masquage voisé et trame non voisée.
        if st.loss_cnt != 0
            && st.prev_signal_type == TYPE_VOICED
            && signal_type_frame != TYPE_VOICED
            && k < MAX_NB_SUBFR / 2
        {
            b_q14 = [0; LTP_ORDER];
            b_q14[LTP_ORDER / 2] = 4096; // 0,25 en Q14
            ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER].copy_from_slice(&b_q14);
            signal_type = TYPE_VOICED;
            ctrl.pitch_l[k] = st.lag_prev;
        }

        if signal_type == TYPE_VOICED {
            lag = ctrl.pitch_l[k].clamp(lag_min, lag_max) as usize;
            if k == 0 || (k == 2 && nlsf_interpolation) {
                // Re-blanchiment de la mémoire avec les nouveaux coefficients.
                let start_idx = ltp_mem_length - lag - order - LTP_ORDER / 2;
                if k == 2 {
                    st.out_buf[ltp_mem_length..ltp_mem_length + 2 * subfr_length]
                        .copy_from_slice(&xq[..2 * subfr_length]);
                }
                let input_start = start_idx + k * subfr_length;
                let len = ltp_mem_length - start_idx;
                lpc_analysis_filter(
                    &mut s_ltp[start_idx..ltp_mem_length],
                    &st.out_buf[input_start..input_start + len],
                    &a_q12,
                    order,
                );
                if k == 0 {
                    inv_gain_q31 = smulwb(inv_gain_q31, ctrl.ltp_scale_q14).wrapping_shl(2);
                }
                for i in 0..lag + LTP_ORDER / 2 {
                    s_ltp_q15[s_ltp_buf_idx - i - 1] = smulwb(inv_gain_q31, i32::from(s_ltp[ltp_mem_length - i - 1]));
                }
            } else if gain_adj_q16 != 1 << 16 {
                for i in 0..lag + LTP_ORDER / 2 {
                    let idx = s_ltp_buf_idx - i - 1;
                    s_ltp_q15[idx] = smulww(gain_adj_q16, s_ltp_q15[idx]);
                }
            }
        }

        let exc_start = k * subfr_length;
        if signal_type == TYPE_VOICED {
            // Prédiction long terme.
            let b: [i32; LTP_ORDER] = b_q14.map(i32::from);
            let pred_start = s_ltp_buf_idx + LTP_ORDER / 2 - lag;
            for i in 0..subfr_length {
                let taps = &s_ltp_q15[pred_start + i + 1 - LTP_ORDER..=pred_start + i];
                let mut ltp_pred_q13: i32 = 2;
                for (j, &coef) in b.iter().enumerate() {
                    ltp_pred_q13 = smlawb(ltp_pred_q13, taps[LTP_ORDER - 1 - j], coef);
                }
                let res = st.exc_q14[exc_start + i].wrapping_add(ltp_pred_q13.wrapping_shl(1));
                res_q14[i] = res;
                s_ltp_q15[s_ltp_buf_idx] = res.wrapping_shl(1);
                s_ltp_buf_idx += 1;
            }
        } else {
            res_q14[..subfr_length].copy_from_slice(&st.exc_q14[exc_start..exc_start + subfr_length]);
        }

        // Prédiction court terme et mise à l'échelle par le gain.
        let a: [i32; MAX_LPC_ORDER] = a_q12.map(i32::from);
        let out = &mut xq[exc_start..exc_start + subfr_length];
        for i in 0..subfr_length {
            let mut lpc_pred_q10 = (order >> 1) as i32;
            let hist = &s_lpc_q14[i..i + MAX_LPC_ORDER];
            for j in 0..order {
                lpc_pred_q10 = smlawb(lpc_pred_q10, hist[MAX_LPC_ORDER - 1 - j], a[j]);
            }
            let value = add_sat32(res_q14[i], lshift_sat32(lpc_pred_q10, 4));
            s_lpc_q14[MAX_LPC_ORDER + i] = value;
            out[i] = sat16(rshift_round(smulww(value, gain_q10), 8));
        }
        s_lpc_q14.copy_within(subfr_length..subfr_length + MAX_LPC_ORDER, 0);
    }
    st.slpc_q14_buf.copy_from_slice(&s_lpc_q14[..MAX_LPC_ORDER]);
}
