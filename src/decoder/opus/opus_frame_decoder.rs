//! Décodeur d'un flux Opus élémentaire (1 ou 2 canaux, RFC 6716, section 4) : SILK, CELT
//! ou hybride selon le TOC, trames redondantes CELT et transitions entre modes comme le
//! décodeur de référence (`opus_decode_frame`). Sortie flottante entrelacée à 48 kHz.
//!
//! FEC (`decode_fec` de la référence) : une perte suivie d'un paquet SILK ou hybride
//! portant des trames LBRR est reconstruite à partir d'elles (bande haute hybride masquée
//! par CELT) ; sinon, et hors de la durée couverte par la redondance, masquage pur (PLC).

use super::opus_celt_decoder::{CeltDecoder, CeltInput};
use super::opus_celt_tables::WINDOW;
use super::opus_packet::{OpusBandwidth, OpusMode, OpusToc, parse_packet};
use super::opus_range_decoder::OpusRangeDecoder;
use super::opus_silk_decoder::{SilkControl, SilkDecoder, lbrr_present};

const F20: usize = 960;
const F10: usize = 480;
const F5: usize = 240;
const F2_5: usize = 120;
/// Plus long paquet : 120 ms.
pub(crate) const MAX_PACKET_SAMPLES: usize = 5760;

/// Paquet ou trame indécodable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InvalidPacket;

pub(crate) struct OpusFrameDecoder {
    channels: usize,
    silk: SilkDecoder,
    celt: CeltDecoder,
    stream_channels: usize,
    bandwidth: OpusBandwidth,
    mode: OpusMode,
    prev_mode: Option<OpusMode>,
    /// Durée d'une trame du dernier paquet.
    frame_size: usize,
    prev_redundancy: bool,
    /// Canaux codés et fréquence interne du dernier appel SILK avec données : le masquage
    /// les reprend (`DecControl` persistant de la référence).
    silk_channels: usize,
    silk_rate: u32,
    range_final: u32,
    pcm_silk: Vec<i16>,
    transition: Vec<f32>,
    redundant: Vec<f32>,
}

impl OpusFrameDecoder {
    pub(crate) fn new(channels: usize) -> Self {
        let channels = channels.clamp(1, 2);
        Self {
            channels,
            silk: SilkDecoder::new(),
            celt: CeltDecoder::new(channels),
            stream_channels: channels,
            bandwidth: OpusBandwidth::Full,
            mode: OpusMode::Celt,
            prev_mode: None,
            frame_size: F2_5,
            prev_redundancy: false,
            silk_channels: channels,
            silk_rate: 16000,
            range_final: 0,
            pcm_silk: vec![0; MAX_PACKET_SAMPLES / 2 * channels],
            transition: vec![0.0; F5 * channels],
            redundant: vec![0.0; F5 * channels],
        }
    }

    /// `OPUS_RESET_STATE`.
    pub(crate) fn reset(&mut self) {
        self.silk.reset();
        self.celt.reset();
        self.stream_channels = self.channels;
        self.bandwidth = OpusBandwidth::Full;
        self.mode = OpusMode::Celt;
        self.prev_mode = None;
        self.frame_size = F2_5;
        self.prev_redundancy = false;
        self.range_final = 0;
    }

    pub(crate) fn set_phase_inversion_disabled(&mut self, disabled: bool) {
        self.celt.set_phase_inversion_disabled(disabled);
    }

    /// Intervalle final du dernier paquet (contrôle de conformité).
    pub(crate) fn final_range(&self) -> u32 {
        self.range_final
    }

    /// `opus_decode_native` : décode un paquet (ou masque une perte si `packet` est vide)
    /// dans `pcm` (entrelacé). Rend (échantillons par canal, octets consommés).
    pub(crate) fn decode_packet(
        &mut self,
        packet: &[u8],
        pcm: &mut [f32],
        max_samples: usize,
        self_delimited: bool,
    ) -> Result<(usize, usize), InvalidPacket> {
        if packet.is_empty() {
            let samples = self.decode_frame(None, pcm, max_samples, false)?;
            return Ok((samples, 0));
        }
        let toc = OpusToc::parse(packet[0]);
        self.mode = toc.mode;
        self.bandwidth = toc.bandwidth;
        self.frame_size = toc.frame_size;
        self.stream_channels = if toc.stereo { 2 } else { 1 };
        let frames = parse_packet(packet, self_delimited).ok_or(InvalidPacket)?;
        if frames.count * toc.frame_size > max_samples {
            return Err(InvalidPacket);
        }
        let mut samples = 0;
        for index in 0..frames.count {
            let frame = &packet[frames.offsets[index]..frames.offsets[index] + frames.sizes[index]];
            let output = &mut pcm[samples * self.channels..];
            samples += self.decode_frame(Some(frame), output, max_samples - samples, false)?;
        }
        Ok((samples, frames.packet_len))
    }

    /// Masque exactement `size` échantillons (multiple de 2,5 ms) dans `pcm` ; un masquage
    /// impossible est complété de silence.
    pub(crate) fn conceal(&mut self, pcm: &mut [f32], size: usize) {
        let channels = self.channels;
        let size = size.min(pcm.len() / channels);
        let mut done = 0;
        while done < size {
            match self.decode_frame(None, &mut pcm[done * channels..], size - done, false) {
                Ok(samples) if samples > 0 => done += samples,
                _ => {
                    pcm[done * channels..size * channels].fill(0.0);
                    break;
                }
            }
        }
    }

    /// `opus_decode_native` avec `decode_fec` : reconstruit les `size` échantillons perdus
    /// avant `packet` (multiple de 2,5 ms). Seule la fin, de la durée d'une trame de
    /// `packet`, peut venir des trames LBRR de sa première trame ; le reste, ou le tout sans
    /// LBRR (CELT, redondance absente, durée trop courte), est masqué. Rend les octets de
    /// `packet` consommés (`None` s'il est illisible) et l'emploi effectif de la redondance.
    pub(crate) fn decode_fec(
        &mut self,
        packet: &[u8],
        pcm: &mut [f32],
        size: usize,
        self_delimited: bool,
    ) -> (Option<usize>, bool) {
        let channels = self.channels;
        let size = size.min(pcm.len() / channels);
        let parsed = match packet.first() {
            Some(&toc) => parse_packet(packet, self_delimited).map(|frames| (OpusToc::parse(toc), frames)),
            None => None,
        };
        let Some((toc, frames)) = parsed else {
            self.conceal(pcm, size);
            return (None, false);
        };
        let frame_size = toc.frame_size;
        let first = &packet[frames.offsets[0]..frames.offsets[0] + frames.sizes[0]];
        let previous_celt = self.prev_mode.is_some() && self.mode == OpusMode::Celt;
        let usable = toc.mode != OpusMode::Celt
            && !previous_celt
            && size % F2_5 == 0
            && size >= frame_size
            && lbrr_present(first, if toc.stereo { 2 } else { 1 }, (1000 * frame_size / 48000) as u32);
        if !usable {
            self.conceal(pcm, size);
            return (Some(frames.packet_len), false);
        }
        let plc = size - frame_size;
        self.conceal(pcm, plc);
        self.mode = toc.mode;
        self.bandwidth = toc.bandwidth;
        self.frame_size = frame_size;
        self.stream_channels = if toc.stereo { 2 } else { 1 };
        let output = &mut pcm[plc * channels..];
        match self.decode_frame(Some(first), output, frame_size, true) {
            Ok(samples) if samples == frame_size => (Some(frames.packet_len), true),
            _ => {
                self.conceal(output, frame_size);
                (Some(frames.packet_len), false)
            }
        }
    }

    /// `opus_decode_frame`.
    /// `fec` : trame LBRR de `data` (SILK) et masquage de la bande CELT.
    fn decode_frame(
        &mut self,
        data: Option<&[u8]>,
        pcm: &mut [f32],
        frame_size: usize,
        fec: bool,
    ) -> Result<usize, InvalidPacket> {
        let channels = self.channels;
        let mut frame_size = frame_size;
        if frame_size < F2_5 {
            return Err(InvalidPacket);
        }
        let data = match data {
            Some(data) if data.len() > 1 => Some(data),
            _ => {
                frame_size = frame_size.min(self.frame_size);
                None
            }
        };
        let empty: [u8; 0] = [];
        let mut range = OpusRangeDecoder::new(data.unwrap_or(&empty));
        let mut len = data.map_or(0, <[u8]>::len);
        let (mut audio_size, mode) = match data {
            Some(_) => (self.frame_size, self.mode),
            None => {
                // Masquage dans le dernier mode (CELT si la trame finissait par de la redondance).
                let mode = if self.prev_redundancy { Some(OpusMode::Celt) } else { self.prev_mode };
                let Some(mode) = mode else {
                    pcm[..frame_size * channels].fill(0.0);
                    return Ok(frame_size);
                };
                (frame_size, mode)
            }
        };
        if data.is_none() {
            // Masquage par tranches de 2,5, 5, 10 ou 20 ms.
            if audio_size > F20 {
                let mut done = 0;
                while done < audio_size {
                    let samples =
                        self.decode_frame(None, &mut pcm[done * channels..], (audio_size - done).min(F20), false)?;
                    if samples == 0 {
                        return Err(InvalidPacket);
                    }
                    done += samples;
                }
                return Ok(frame_size);
            } else if audio_size < F20 {
                if audio_size > F10 {
                    audio_size = F10;
                } else if mode != OpusMode::Silk && audio_size > F5 && audio_size < F10 {
                    audio_size = F5;
                }
            }
        }

        let mut transition = false;
        let mut transition_buffer = std::mem::take(&mut self.transition);
        if data.is_some()
            && let Some(prev_mode) = self.prev_mode
            && ((mode == OpusMode::Celt && prev_mode != OpusMode::Celt && !self.prev_redundancy)
                || (mode != OpusMode::Celt && prev_mode == OpusMode::Celt))
        {
            transition = true;
            if mode == OpusMode::Celt {
                let size = F5.min(audio_size);
                let result = self.decode_frame(None, &mut transition_buffer, size, false);
                if result.is_err() {
                    self.transition = transition_buffer;
                    return Err(InvalidPacket);
                }
            }
        }
        let result = self.decode_frame_body(
            data,
            &mut range,
            &mut len,
            pcm,
            frame_size,
            audio_size,
            mode,
            transition,
            &mut transition_buffer,
            fec,
        );
        self.transition = transition_buffer;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_frame_body(
        &mut self,
        data: Option<&[u8]>,
        range: &mut OpusRangeDecoder,
        len: &mut usize,
        pcm: &mut [f32],
        frame_size: usize,
        audio_size: usize,
        mode: OpusMode,
        mut transition: bool,
        transition_buffer: &mut [f32],
        fec: bool,
    ) -> Result<usize, InvalidPacket> {
        let channels = self.channels;
        if audio_size > frame_size {
            return Err(InvalidPacket);
        }
        let frame_size = audio_size;

        // SILK.
        if mode != OpusMode::Celt {
            if self.prev_mode == Some(OpusMode::Celt) {
                self.silk.reset();
            }
            if data.is_some() {
                self.silk_channels = self.stream_channels;
                self.silk_rate = match (mode, self.bandwidth) {
                    (OpusMode::Silk, OpusBandwidth::Narrow) => 8000,
                    (OpusMode::Silk, OpusBandwidth::Medium) => 12000,
                    _ => 16000,
                };
            }
            let control = SilkControl {
                channels_api: channels,
                channels_internal: self.silk_channels,
                internal_rate: self.silk_rate,
                payload_ms: (1000 * audio_size as u32 / 48000).max(10),
            };
            let lost = match data {
                None => 1,
                Some(_) if fec => 2,
                Some(_) => 0,
            };
            let mut decoded = 0;
            while decoded < frame_size {
                let output = &mut self.pcm_silk[decoded * channels..];
                let samples = match self.silk.decode(&control, lost, decoded == 0, range, output) {
                    Ok(samples) if samples > 0 => samples,
                    _ if lost != 0 => {
                        let count = (frame_size - decoded) * channels;
                        output[..count].fill(0);
                        frame_size - decoded
                    }
                    _ => return Err(InvalidPacket),
                };
                decoded += samples;
            }
        }

        let mut redundancy = false;
        let mut celt_to_silk = false;
        let mut redundancy_bytes = 0usize;
        if data.is_some()
            && !fec
            && mode != OpusMode::Celt
            && range.tell() + 17 + 20 * i32::from(self.mode == OpusMode::Hybrid) <= 8 * *len as i32
        {
            redundancy = if mode == OpusMode::Hybrid { range.decode_bit_logp(12) } else { true };
            if redundancy {
                celt_to_silk = range.decode_bit_logp(1);
                redundancy_bytes = if mode == OpusMode::Hybrid {
                    range.decode_uint(256) as usize + 2
                } else {
                    len.saturating_sub(((range.tell() + 7) >> 3) as usize)
                };
                if redundancy_bytes > *len || ((*len - redundancy_bytes) * 8) < range.tell() as usize {
                    *len = 0;
                    redundancy_bytes = 0;
                    redundancy = false;
                } else {
                    *len -= redundancy_bytes;
                }
                range.shrink(redundancy_bytes);
            }
        }
        let start_band = if mode != OpusMode::Celt { 17 } else { 0 };
        if data.is_some() {
            self.celt.set_end_band(match self.bandwidth {
                OpusBandwidth::Narrow => 13,
                OpusBandwidth::Medium | OpusBandwidth::Wide => 17,
                OpusBandwidth::SuperWide => 19,
                OpusBandwidth::Full => 21,
            });
        }
        self.celt.set_stream_channels(self.stream_channels);
        if redundancy {
            transition = false;
        }
        if transition && mode != OpusMode::Celt {
            self.decode_frame(None, transition_buffer, F5.min(audio_size), false)?;
        }

        let mut redundant = std::mem::take(&mut self.redundant);
        let redundant_data = match data {
            Some(data) if redundancy => &data[*len..*len + redundancy_bytes],
            _ => &[][..],
        };
        let mut redundant_rng = 0;
        if redundancy && celt_to_silk {
            self.celt.set_start_band(0);
            self.celt.decode(CeltInput::Owned(redundant_data), &mut redundant, F5);
            redundant_rng = self.celt.final_range();
        }
        self.celt.set_start_band(start_band);

        let mut valid = true;
        if mode != OpusMode::Silk {
            let celt_frame_size = F20.min(frame_size);
            if Some(mode) != self.prev_mode && self.prev_mode.is_some() && !self.prev_redundancy {
                self.celt.reset();
            }
            let input = if data.is_some() && !fec { CeltInput::Shared(range, *len) } else { CeltInput::Lost };
            valid = self.celt.decode(input, pcm, celt_frame_size);
        } else {
            pcm[..frame_size * channels].fill(0.0);
            if self.prev_mode == Some(OpusMode::Hybrid) && !(redundancy && celt_to_silk && self.prev_redundancy) {
                self.celt.set_start_band(0);
                self.celt.decode(CeltInput::Owned(&[0xFF, 0xFF]), pcm, F2_5);
            }
        }
        if mode != OpusMode::Celt {
            for (value, &silk) in pcm[..frame_size * channels].iter_mut().zip(self.pcm_silk.iter()) {
                *value += (1.0 / 32768.0) * f32::from(silk);
            }
        }

        if redundancy && !celt_to_silk {
            self.celt.reset();
            self.celt.set_start_band(0);
            self.celt.decode(CeltInput::Owned(redundant_data), &mut redundant, F5);
            redundant_rng = self.celt.final_range();
            let offset = channels * (frame_size - F2_5);
            smooth_fade(&mut pcm[offset..], &redundant[channels * F2_5..], false, channels);
        }
        // Redondance CELT→SILK ignorée si la trame précédente n'utilisait pas CELT.
        if redundancy && celt_to_silk && (self.prev_mode != Some(OpusMode::Silk) || self.prev_redundancy) {
            pcm[..F2_5 * channels].copy_from_slice(&redundant[..F2_5 * channels]);
            smooth_fade(&mut pcm[channels * F2_5..], &redundant[channels * F2_5..], true, channels);
        }
        self.redundant = redundant;
        if transition {
            if audio_size >= F5 {
                pcm[..F2_5 * channels].copy_from_slice(&transition_buffer[..F2_5 * channels]);
                smooth_fade(&mut pcm[channels * F2_5..], &transition_buffer[channels * F2_5..], true, channels);
            } else {
                smooth_fade(pcm, transition_buffer, true, channels);
            }
        }
        self.range_final = if *len <= 1 { 0 } else { range.range() ^ redundant_rng };
        self.prev_mode = Some(mode);
        self.prev_redundancy = redundancy && !celt_to_silk;
        if valid { Ok(audio_size) } else { Err(InvalidPacket) }
    }
}

/// Fondu de 2,5 ms par la fenêtre CELT au carré, en place dans `pcm`. `other_first` : le
/// signal `other` est celui qui s'éteint (sinon c'est `pcm`).
fn smooth_fade(pcm: &mut [f32], other: &[f32], other_first: bool, channels: usize) {
    for c in 0..channels {
        for i in 0..F2_5 {
            let w = WINDOW[i] * WINDOW[i];
            let index = i * channels + c;
            let (in1, in2) = if other_first { (other[index], pcm[index]) } else { (pcm[index], other[index]) };
            pcm[index] = w * in2 + (1.0 - w) * in1;
        }
    }
}

#[cfg(test)]
#[path = "opus_frame_decoder_tests.rs"]
mod tests;
