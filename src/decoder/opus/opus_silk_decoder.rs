//! Décodeur SILK d'Opus (RFC 6716, section 4.2, avec les correctifs de la RFC 8251) :
//! traduction de dec_API.c. Une trame SILK de 10 ou 20 ms par appel, sortie 16 bits
//! entrelacée à la fréquence de sortie (48 kHz par défaut). Aucune allocation après `new`.

use std::fmt;

use super::opus_range_decoder::OpusRangeDecoder;
use super::opus_silk_frame::{
    CODE_CONDITIONALLY, CODE_INDEPENDENTLY, CODE_INDEPENDENTLY_NO_LTP_SCALING, FLAG_DECODE_LBRR, FLAG_DECODE_NORMAL,
    FLAG_PACKET_LOST, MAX_FRAME_LENGTH, MAX_FRAMES_PER_PACKET, SilkChannelState, TYPE_NO_VOICE_ACTIVITY, TYPE_VOICED,
    decode_frame,
};
use super::opus_silk_indices::{decode_indices, decode_pulses};
use super::opus_silk_stereo::{SilkStereoState, stereo_decode_mid_only, stereo_decode_pred, stereo_ms_to_lr};
use super::opus_silk_tables::{SILK_LBRR_FLAGS_2_ICDF, SILK_LBRR_FLAGS_3_ICDF};

/// Fréquence de sortie maximale (kHz) et durée maximale d'un appel (ms).
const MAX_API_FS_KHZ: usize = 48;
const MAX_FRAME_LENGTH_MS: usize = 20;
const MAX_OUTPUT_PER_CHANNEL: usize = MAX_API_FS_KHZ * MAX_FRAME_LENGTH_MS;

/// Paramètres d'un appel au décodeur (`silk_DecControlStruct`, partie entrée).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SilkControl {
    /// Canaux de sortie (1 ou 2).
    pub(crate) channels_api: usize,
    /// Canaux codés (1 ou 2, bit stéréo du TOC).
    pub(crate) channels_internal: usize,
    /// Fréquence interne : 8000, 12000 ou 16000.
    pub(crate) internal_rate: u32,
    /// Durée du paquet : 10, 20, 40 ou 60 ms (0 : perte, traité comme 10 ms).
    pub(crate) payload_ms: u32,
}

/// Erreurs d'appel du décodeur SILK (jamais causées par le contenu du flux).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SilkError {
    InvalidFrameSize,
    InvalidSampleRate,
    InvalidChannels,
    InvalidLossFlag,
    InvalidState,
    OutputTooSmall,
}

impl fmt::Display for SilkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidFrameSize => "SILK : durée de paquet invalide",
            Self::InvalidSampleRate => "SILK : fréquence d'échantillonnage invalide",
            Self::InvalidChannels => "SILK : nombre de canaux invalide",
            Self::InvalidLossFlag => "SILK : indicateur de perte invalide",
            Self::InvalidState => "SILK : appel incohérent avec l'état du décodeur",
            Self::OutputTooSmall => "SILK : tampon de sortie trop petit",
        })
    }
}

impl std::error::Error for SilkError {}

/// Décodeur SILK complet : deux canaux, état stéréo, rééchantillonneurs et tampons de travail.
pub(crate) struct SilkDecoder {
    channels: [SilkChannelState; 2],
    stereo: SilkStereoState,
    n_channels_api: usize,
    n_channels_internal: usize,
    prev_decode_only_middle: bool,
    api_rate: i32,
    prev_pitch_lag: i32,
    /// Sorties des canaux à la fréquence interne, précédées de 2 échantillons d'historique.
    frame_out: [[i16; MAX_FRAME_LENGTH + 2]; 2],
    resampled: [i16; MAX_OUTPUT_PER_CHANNEL],
    pulses: [i32; MAX_FRAME_LENGTH],
}

impl SilkDecoder {
    /// Décodeur à 48 kHz.
    pub(crate) fn new() -> Self {
        Self::with_api_rate(48000)
    }

    /// Décodeur pour une fréquence de sortie de 8000, 12000, 16000, 24000 ou 48000 Hz
    /// (toute autre valeur est ramenée à 48000).
    pub(crate) fn with_api_rate(api_rate: u32) -> Self {
        let api_rate = match api_rate {
            8000 | 12000 | 16000 | 24000 | 48000 => api_rate as i32,
            _ => 48000,
        };
        Self {
            channels: [SilkChannelState::new(), SilkChannelState::new()],
            stereo: SilkStereoState::default(),
            n_channels_api: 0,
            n_channels_internal: 0,
            prev_decode_only_middle: false,
            api_rate,
            prev_pitch_lag: 0,
            frame_out: [[0; MAX_FRAME_LENGTH + 2]; 2],
            resampled: [0; MAX_OUTPUT_PER_CHANNEL],
            pulses: [0; MAX_FRAME_LENGTH],
        }
    }

    /// `silk_ResetDecoder` de libopus : réinitialise les deux canaux et l'état stéréo
    /// (la référence de la RFC 6716 conservait ce dernier).
    pub(crate) fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.init();
        }
        self.stereo = SilkStereoState::default();
        self.prev_decode_only_middle = false;
    }

    /// Dernier retard de hauteur tonale à 48 kHz (0 si la trame n'était pas voisée).
    #[allow(dead_code)]
    pub(crate) fn prev_pitch_lag(&self) -> i32 {
        self.prev_pitch_lag
    }

    /// `silk_Decode` : décode une trame SILK de 10 ou 20 ms dans `output` (entrelacé,
    /// `channels_api` canaux) et rend le nombre d'échantillons par canal.
    /// `lost` : 0 décodage normal, 1 paquet perdu (masquage, `range` inutilisé), 2 décodage LBRR.
    /// `new_packet` n'est vrai qu'au premier appel pour un paquet.
    pub(crate) fn decode(
        &mut self,
        control: &SilkControl,
        lost: u8,
        new_packet: bool,
        range: &mut OpusRangeDecoder,
        output: &mut [i16],
    ) -> Result<usize, SilkError> {
        let n_int = control.channels_internal;
        let n_api = control.channels_api;
        if !(1..=2).contains(&n_int) || !(1..=2).contains(&n_api) {
            return Err(SilkError::InvalidChannels);
        }
        if lost > FLAG_DECODE_LBRR {
            return Err(SilkError::InvalidLossFlag);
        }

        if new_packet {
            for channel in &mut self.channels[..n_int] {
                channel.n_frames_decoded = 0;
            }
        }
        // Passage mono → stéréo dans le flux : réinitialise le second canal.
        if n_int > self.n_channels_internal {
            self.channels[1].init();
        }
        let stereo_to_mono = n_int == 1
            && self.n_channels_internal == 2
            && i64::from(control.internal_rate) == 1000 * i64::from(self.channels[0].fs_khz);

        if self.channels[0].n_frames_decoded == 0 {
            let (frames_per_packet, nb_subfr) = match control.payload_ms {
                0 | 10 => (1, 2),
                20 => (1, 4),
                40 => (2, 4),
                60 => (3, 4),
                _ => return Err(SilkError::InvalidFrameSize),
            };
            let fs_khz = (control.internal_rate >> 10) as i32 + 1;
            for channel in &mut self.channels[..n_int] {
                channel.n_frames_per_packet = frames_per_packet;
                channel.nb_subfr = nb_subfr;
                if !matches!(fs_khz, 8 | 12 | 16) {
                    return Err(SilkError::InvalidSampleRate);
                }
                channel.set_fs(fs_khz, self.api_rate);
            }
        }

        // Un canal jamais configuré (nouveau canal hors début de paquet) : appel incohérent.
        let configured = |c: &SilkChannelState| matches!(c.fs_khz, 8 | 12 | 16) && matches!(c.nb_subfr, 2 | 4);
        if !self.channels[..n_int].iter().all(configured) {
            return Err(SilkError::InvalidState);
        }

        if n_api == 2 && n_int == 2 && (self.n_channels_api == 1 || self.n_channels_internal == 1) {
            self.stereo.pred_prev_q13 = [0; 2];
            self.stereo.s_side = [0; 2];
            self.channels[1].resampler = self.channels[0].resampler;
        }
        self.n_channels_api = n_api;
        self.n_channels_internal = n_int;

        // Taille de sortie connue avant toute lecture du flux.
        let fs_khz = self.channels[0].fs_khz;
        let frame_length = self.channels[0].frame_length;
        let n_samples_out = (frame_length as i64 * i64::from(self.api_rate) / (i64::from(fs_khz) * 1000)) as usize;
        if output.len() < n_samples_out * n_api {
            return Err(SilkError::OutputTooSmall);
        }

        let mut ms_pred_q13 = [0i32; 2];
        let mut decode_only_middle = false;
        if lost != FLAG_PACKET_LOST && self.channels[0].n_frames_decoded == 0 {
            // Premier appel du paquet : drapeaux VAD et LBRR.
            for channel in &mut self.channels[..n_int] {
                for i in 0..channel.n_frames_per_packet {
                    channel.vad_flags[i] = range.decode_bit_logp(1);
                }
                channel.lbrr_flag = range.decode_bit_logp(1);
            }
            for channel in &mut self.channels[..n_int] {
                channel.lbrr_flags = [false; MAX_FRAMES_PER_PACKET];
                if channel.lbrr_flag {
                    if channel.n_frames_per_packet == 1 {
                        channel.lbrr_flags[0] = true;
                    } else {
                        let icdf: &[u8] = if channel.n_frames_per_packet == 2 {
                            &SILK_LBRR_FLAGS_2_ICDF
                        } else {
                            &SILK_LBRR_FLAGS_3_ICDF
                        };
                        let symbol = range.decode_icdf(icdf, 8) + 1;
                        for i in 0..channel.n_frames_per_packet {
                            channel.lbrr_flags[i] = (symbol >> i) & 1 != 0;
                        }
                    }
                }
            }
            if lost == FLAG_DECODE_NORMAL {
                // Décodage normal : saute les trames LBRR.
                for i in 0..self.channels[0].n_frames_per_packet {
                    for n in 0..n_int {
                        if !self.channels[n].lbrr_flags[i] {
                            continue;
                        }
                        if n_int == 2 && n == 0 {
                            stereo_decode_pred(range, &mut ms_pred_q13);
                            if !self.channels[1].lbrr_flags[i] {
                                decode_only_middle = stereo_decode_mid_only(range);
                            }
                        }
                        let cond_coding = if i > 0 && self.channels[n].lbrr_flags[i - 1] {
                            CODE_CONDITIONALLY
                        } else {
                            CODE_INDEPENDENTLY
                        };
                        let channel = &mut self.channels[n];
                        decode_indices(channel, range, i, true, cond_coding);
                        decode_pulses(
                            range,
                            &mut self.pulses,
                            i32::from(channel.indices.signal_type),
                            i32::from(channel.indices.quant_offset_type),
                            channel.frame_length,
                        );
                    }
                }
            }
        }

        // Prédicteurs milieu/côté.
        if n_int == 2 {
            let frame = self.channels[0].n_frames_decoded;
            let lbrr_mid = flag(&self.channels[0].lbrr_flags, frame);
            if lost == FLAG_DECODE_NORMAL || (lost == FLAG_DECODE_LBRR && lbrr_mid) {
                stereo_decode_pred(range, &mut ms_pred_q13);
                let side_absent = (lost == FLAG_DECODE_NORMAL && !flag(&self.channels[1].vad_flags, frame))
                    || (lost == FLAG_DECODE_LBRR && !flag(&self.channels[1].lbrr_flags, frame));
                decode_only_middle = side_absent && stereo_decode_mid_only(range);
            } else {
                ms_pred_q13 = self.stereo.pred_prev_q13.map(i32::from);
            }
        }

        // Première trame avec canal côté après des trames milieu seul : réinitialise sa prédiction.
        if n_int == 2 && !decode_only_middle && self.prev_decode_only_middle {
            let side = &mut self.channels[1];
            side.out_buf.fill(0);
            side.slpc_q14_buf = [0; 16];
            side.lag_prev = 100;
            side.last_gain_index = 10;
            side.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
            side.first_frame_after_reset = true;
        }

        let has_side = if lost == FLAG_DECODE_NORMAL {
            !decode_only_middle
        } else {
            !self.prev_decode_only_middle
                || (n_int == 2
                    && lost == FLAG_DECODE_LBRR
                    && flag(&self.channels[1].lbrr_flags, self.channels[1].n_frames_decoded))
        };

        let mut n_samples_out_dec = 0;
        for n in 0..n_int {
            if n == 0 || has_side {
                let frame_index = self.channels[0].n_frames_decoded as isize - n as isize;
                let cond_coding = if frame_index <= 0 {
                    CODE_INDEPENDENTLY
                } else if lost == FLAG_DECODE_LBRR {
                    if flag(&self.channels[n].lbrr_flags, frame_index as usize - 1) {
                        CODE_CONDITIONALLY
                    } else {
                        CODE_INDEPENDENTLY
                    }
                } else if n > 0 && self.prev_decode_only_middle {
                    CODE_INDEPENDENTLY_NO_LTP_SCALING
                } else {
                    CODE_CONDITIONALLY
                };
                n_samples_out_dec = decode_frame(
                    &mut self.channels[n],
                    range,
                    &mut self.frame_out[n][2..],
                    lost,
                    cond_coding,
                    &mut self.pulses,
                );
            } else {
                self.frame_out[n][2..2 + n_samples_out_dec].fill(0);
            }
            self.channels[n].n_frames_decoded += 1;
        }

        let [mid, side] = &mut self.frame_out;
        if n_api == 2 && n_int == 2 {
            stereo_ms_to_lr(&mut self.stereo, mid, side, &ms_pred_q13, fs_khz as usize, n_samples_out_dec);
        } else {
            mid[..2].copy_from_slice(&self.stereo.s_mid);
            self.stereo.s_mid.copy_from_slice(&mid[n_samples_out_dec..n_samples_out_dec + 2]);
        }

        // Rééchantillonnage et entrelacement.
        let input_len = n_samples_out_dec;
        for n in 0..n_api.min(n_int) {
            let input = &self.frame_out[n][1..1 + input_len];
            if n_api == 2 {
                self.channels[n].resampler.process(&mut self.resampled[..n_samples_out], input);
                for (frame, &sample) in output.as_chunks_mut::<2>().0.iter_mut().zip(&self.resampled[..n_samples_out]) {
                    frame[n] = sample;
                }
            } else {
                self.channels[n].resampler.process(&mut output[..n_samples_out], input);
            }
        }
        if n_api == 2 && n_int == 1 {
            if stereo_to_mono {
                // Rééchantillonne aussi le canal droit d'un flux stéréo devenu mono.
                let input = &self.frame_out[0][1..1 + input_len];
                self.channels[1].resampler.process(&mut self.resampled[..n_samples_out], input);
                for (frame, &sample) in output.as_chunks_mut::<2>().0.iter_mut().zip(&self.resampled[..n_samples_out]) {
                    frame[1] = sample;
                }
            } else {
                for frame in output[..2 * n_samples_out].as_chunks_mut::<2>().0 {
                    frame[1] = frame[0];
                }
            }
        }

        // Retard de hauteur tonale exporté, mesuré à 48 kHz.
        self.prev_pitch_lag = if self.channels[0].prev_signal_type == TYPE_VOICED {
            let mult = [6, 4, 3][(((fs_khz - 8) >> 2).clamp(0, 2)) as usize];
            self.channels[0].lag_prev * mult
        } else {
            0
        };

        if lost == FLAG_PACKET_LOST {
            // Après une perte, pas de bornage du gain : évite un rebond d'énergie.
            for channel in &mut self.channels[..self.n_channels_internal] {
                channel.last_gain_index = 10;
            }
        } else {
            self.prev_decode_only_middle = decode_only_middle;
        }
        Ok(n_samples_out)
    }
}

/// La trame Opus SILK ou hybride `frame` porte-t-elle des trames LBRR (redondance de la
/// trame précédente) ? Lit seulement les drapeaux VAD et LBRR de tête de chaque canal.
pub(crate) fn lbrr_present(frame: &[u8], channels: usize, payload_ms: u32) -> bool {
    let frames = match payload_ms {
        10 | 20 => 1,
        40 => 2,
        60 => 3,
        _ => return false,
    };
    if frame.len() <= 1 {
        return false;
    }
    let mut range = OpusRangeDecoder::new(frame);
    let mut present = false;
    for _ in 0..channels.clamp(1, 2) {
        for _ in 0..frames {
            range.decode_bit_logp(1);
        }
        present |= range.decode_bit_logp(1);
    }
    present
}

/// Drapeau d'une trame du paquet (faux au-delà de la 3e).
#[inline]
fn flag(flags: &[bool; MAX_FRAMES_PER_PACKET], index: usize) -> bool {
    flags.get(index).copied().unwrap_or(false)
}

#[cfg(test)]
#[path = "opus_silk_decoder_tests.rs"]
mod tests;
