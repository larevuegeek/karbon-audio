//! Lecture des paramètres d'une trame SILK dans le flux entropique : indices (type de signal,
//! gains, NLSF, hauteur tonale, LTP, graine) et impulsions d'excitation (RFC 6716, 4.2.7).

use super::opus_range_decoder::OpusRangeDecoder;
use super::opus_silk_frame::{
    CODE_CONDITIONALLY, CODE_INDEPENDENTLY, MAX_FRAME_LENGTH, MAX_NB_SUBFR, SilkChannelState, TYPE_VOICED,
};
use super::opus_silk_nlsf::{MAX_LPC_ORDER, nlsf_unpack};
use super::opus_silk_tables::*;

const SHELL_CODEC_FRAME_LENGTH: usize = 16;
const MAX_NB_SHELL_BLOCKS: usize = MAX_FRAME_LENGTH / SHELL_CODEC_FRAME_LENGTH;
const MAX_PULSES: usize = 16;
const N_RATE_LEVELS: usize = 10;
const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;

/// Indices quantifiés d'une trame (`SideInfoIndices`).
#[derive(Clone, Copy, Default)]
pub(crate) struct SilkIndices {
    pub(crate) gains_indices: [i8; MAX_NB_SUBFR],
    pub(crate) ltp_index: [i8; MAX_NB_SUBFR],
    pub(crate) nlsf_indices: [i8; MAX_LPC_ORDER + 1],
    pub(crate) lag_index: i16,
    pub(crate) contour_index: i8,
    pub(crate) signal_type: i8,
    pub(crate) quant_offset_type: i8,
    pub(crate) nlsf_interp_coef_q2: i8,
    pub(crate) per_index: i8,
    pub(crate) ltp_scale_index: i8,
    pub(crate) seed: i8,
}

/// `silk_decode_indices`.
pub(crate) fn decode_indices(
    st: &mut SilkChannelState,
    range: &mut OpusRangeDecoder,
    frame_index: usize,
    decode_lbrr: bool,
    cond_coding: i32,
) {
    let nb_subfr = st.nb_subfr;
    let ix = if decode_lbrr || st.vad_flags[frame_index.min(2)] {
        range.decode_icdf(&SILK_TYPE_OFFSET_VAD_ICDF, 8) + 2
    } else {
        range.decode_icdf(&SILK_TYPE_OFFSET_NO_VAD_ICDF, 8)
    };
    let indices = &mut st.indices;
    indices.signal_type = (ix >> 1) as i8;
    indices.quant_offset_type = (ix & 1) as i8;

    // Gains : premier sous-bloc absolu ou différentiel, puis différentiels.
    if cond_coding == CODE_CONDITIONALLY {
        indices.gains_indices[0] = range.decode_icdf(&SILK_DELTA_GAIN_ICDF, 8) as i8;
    } else {
        let msb = range.decode_icdf(&SILK_GAIN_ICDF[indices.signal_type as usize], 8);
        let lsb = range.decode_icdf(&SILK_UNIFORM8_ICDF, 8);
        indices.gains_indices[0] = ((msb << 3) + lsb) as i8;
    }
    for gain in &mut indices.gains_indices[1..nb_subfr] {
        *gain = range.decode_icdf(&SILK_DELTA_GAIN_ICDF, 8) as i8;
    }

    // NLSF.
    let cb = st.nlsf_cb;
    let cb1_offset = (indices.signal_type as usize >> 1) * cb.n_vectors;
    let cb1 = range.decode_icdf(&cb.cb1_icdf[cb1_offset..], 8);
    indices.nlsf_indices[0] = cb1 as i8;
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1);
    for i in 0..cb.order {
        let table = &cb.ec_icdf[(ec_ix[i] as usize).min(cb.ec_icdf.len() - 1)..];
        let mut value = range.decode_icdf(table, 8) as i32;
        if value == 0 {
            value -= range.decode_icdf(&SILK_NLSF_EXT_ICDF, 8) as i32;
        } else if value == 2 * NLSF_QUANT_MAX_AMPLITUDE {
            value += range.decode_icdf(&SILK_NLSF_EXT_ICDF, 8) as i32;
        }
        indices.nlsf_indices[i + 1] = (value - NLSF_QUANT_MAX_AMPLITUDE) as i8;
    }
    indices.nlsf_interp_coef_q2 =
        if nb_subfr == MAX_NB_SUBFR { range.decode_icdf(&SILK_NLSF_INTERPOLATION_FACTOR_ICDF, 8) as i8 } else { 4 };

    if i32::from(indices.signal_type) == TYPE_VOICED {
        // Retard de hauteur tonale : différentiel si possible, sinon absolu.
        let mut absolute = true;
        if cond_coding == CODE_CONDITIONALLY && st.ec_prev_signal_type == TYPE_VOICED {
            let delta = range.decode_icdf(&SILK_PITCH_DELTA_ICDF, 8) as i16;
            if delta > 0 {
                indices.lag_index = st.ec_prev_lag_index.wrapping_add(delta - 9);
                absolute = false;
            }
        }
        if absolute {
            let high = range.decode_icdf(&SILK_PITCH_LAG_ICDF, 8) as i32 * (st.fs_khz >> 1);
            let low = range.decode_icdf(st.pitch_lag_low_bits_icdf, 8) as i32;
            indices.lag_index = (high + low) as i16;
        }
        st.ec_prev_lag_index = indices.lag_index;
        indices.contour_index = range.decode_icdf(st.pitch_contour_icdf, 8) as i8;

        // Gains LTP.
        let per_index = range.decode_icdf(&SILK_LTP_PER_INDEX_ICDF, 8);
        indices.per_index = per_index as i8;
        let gain_icdf: &[u8] = match per_index {
            0 => &SILK_LTP_GAIN_ICDF_0,
            1 => &SILK_LTP_GAIN_ICDF_1,
            _ => &SILK_LTP_GAIN_ICDF_2,
        };
        for index in &mut indices.ltp_index[..nb_subfr] {
            *index = range.decode_icdf(gain_icdf, 8) as i8;
        }
        indices.ltp_scale_index =
            if cond_coding == CODE_INDEPENDENTLY { range.decode_icdf(&SILK_LTPSCALE_ICDF, 8) as i8 } else { 0 };
    }
    st.ec_prev_signal_type = i32::from(indices.signal_type);
    indices.seed = range.decode_icdf(&SILK_UNIFORM4_ICDF, 8) as i8;
}

/// `silk_decode_pulses` : impulsions d'excitation signées d'une trame (`frame_length` ≤ 320).
pub(crate) fn decode_pulses(
    range: &mut OpusRangeDecoder,
    pulses: &mut [i32; MAX_FRAME_LENGTH],
    signal_type: i32,
    quant_offset_type: i32,
    frame_length: usize,
) {
    let rate_level = range.decode_icdf(&SILK_RATE_LEVELS_ICDF[(signal_type >> 1) as usize & 1], 8);
    let mut iter = frame_length / SHELL_CODEC_FRAME_LENGTH;
    if iter * SHELL_CODEC_FRAME_LENGTH < frame_length {
        iter += 1; // 10 ms à 12 kHz
    }
    let iter = iter.min(MAX_NB_SHELL_BLOCKS);

    // Nombre d'impulsions par bloc et nombre de bits de poids faible.
    let mut sum_pulses = [0i32; MAX_NB_SHELL_BLOCKS];
    let mut n_lshifts = [0i32; MAX_NB_SHELL_BLOCKS];
    let cdf = &SILK_PULSES_PER_BLOCK_ICDF[rate_level.min(N_RATE_LEVELS - 1)];
    for i in 0..iter {
        sum_pulses[i] = range.decode_icdf(cdf, 8) as i32;
        while sum_pulses[i] == MAX_PULSES as i32 + 1 {
            n_lshifts[i] += 1;
            let shift = usize::from(n_lshifts[i] == 10);
            sum_pulses[i] = range.decode_icdf(&SILK_PULSES_PER_BLOCK_ICDF[N_RATE_LEVELS - 1][shift..], 8) as i32;
        }
    }

    // Décodage en coquilles.
    for (block, &sum) in pulses.as_chunks_mut::<SHELL_CODEC_FRAME_LENGTH>().0.iter_mut().zip(&sum_pulses).take(iter) {
        if sum > 0 {
            shell_decoder(block, range, sum);
        } else {
            block.fill(0);
        }
    }

    // Bits de poids faible.
    for i in 0..iter {
        let n_ls = n_lshifts[i];
        if n_ls > 0 {
            for value in &mut pulses[i * SHELL_CODEC_FRAME_LENGTH..(i + 1) * SHELL_CODEC_FRAME_LENGTH] {
                let mut abs_q = *value;
                for _ in 0..n_ls {
                    abs_q = (abs_q << 1) + range.decode_icdf(&SILK_LSB_ICDF, 8) as i32;
                }
                *value = abs_q;
            }
            sum_pulses[i] |= n_ls << 5;
        }
    }

    // Signes (silk_decode_signs).
    let mut icdf = [0u8; 2];
    let sign_offset = 7 * ((quant_offset_type + (signal_type << 1)) as usize).min(5);
    let sign_icdf = &SILK_SIGN_ICDF[sign_offset..sign_offset + 7];
    let blocks = ((frame_length + SHELL_CODEC_FRAME_LENGTH / 2) >> 4).min(MAX_NB_SHELL_BLOCKS);
    for i in 0..blocks {
        let p = sum_pulses[i];
        if p > 0 {
            icdf[0] = sign_icdf[((p & 0x1f) as usize).min(6)];
            for value in &mut pulses[i * SHELL_CODEC_FRAME_LENGTH..(i + 1) * SHELL_CODEC_FRAME_LENGTH] {
                if *value > 0 {
                    let bit = range.decode_icdf(&icdf, 8) as i32;
                    *value *= (bit << 1) - 1;
                }
            }
        }
    }
}

/// Partage `p` impulsions entre deux moitiés (`decode_split`).
#[inline(always)]
fn decode_split(range: &mut OpusRangeDecoder, p: i32, table: &[u8; 152]) -> (i32, i32) {
    if p > 0 {
        let offset = usize::from(SILK_SHELL_CODE_TABLE_OFFSETS[(p as usize).min(16)]);
        let child = range.decode_icdf(&table[offset..], 8) as i32;
        (child, p - child)
    } else {
        (0, 0)
    }
}

/// `silk_shell_decoder` : répartit `pulses4` impulsions sur les 16 positions de `pulses0`.
fn shell_decoder(pulses0: &mut [i32], range: &mut OpusRangeDecoder, pulses4: i32) {
    let mut pulses3 = [0i32; 2];
    let mut pulses2 = [0i32; 4];
    let mut pulses1 = [0i32; 8];
    (pulses3[0], pulses3[1]) = decode_split(range, pulses4, &SILK_SHELL_CODE_TABLE3);
    (pulses2[0], pulses2[1]) = decode_split(range, pulses3[0], &SILK_SHELL_CODE_TABLE2);
    (pulses1[0], pulses1[1]) = decode_split(range, pulses2[0], &SILK_SHELL_CODE_TABLE1);
    (pulses0[0], pulses0[1]) = decode_split(range, pulses1[0], &SILK_SHELL_CODE_TABLE0);
    (pulses0[2], pulses0[3]) = decode_split(range, pulses1[1], &SILK_SHELL_CODE_TABLE0);
    (pulses1[2], pulses1[3]) = decode_split(range, pulses2[1], &SILK_SHELL_CODE_TABLE1);
    (pulses0[4], pulses0[5]) = decode_split(range, pulses1[2], &SILK_SHELL_CODE_TABLE0);
    (pulses0[6], pulses0[7]) = decode_split(range, pulses1[3], &SILK_SHELL_CODE_TABLE0);
    (pulses2[2], pulses2[3]) = decode_split(range, pulses3[1], &SILK_SHELL_CODE_TABLE2);
    (pulses1[4], pulses1[5]) = decode_split(range, pulses2[2], &SILK_SHELL_CODE_TABLE1);
    (pulses0[8], pulses0[9]) = decode_split(range, pulses1[4], &SILK_SHELL_CODE_TABLE0);
    (pulses0[10], pulses0[11]) = decode_split(range, pulses1[5], &SILK_SHELL_CODE_TABLE0);
    (pulses1[6], pulses1[7]) = decode_split(range, pulses2[3], &SILK_SHELL_CODE_TABLE1);
    (pulses0[12], pulses0[13]) = decode_split(range, pulses1[6], &SILK_SHELL_CODE_TABLE0);
    (pulses0[14], pulses0[15]) = decode_split(range, pulses1[7], &SILK_SHELL_CODE_TABLE0);
}
