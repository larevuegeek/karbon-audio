//! Décodeur Opus multiflux (RFC 7845, section 5.1.1) : un paquet porte un flux
//! élémentaire par paire couplée ou canal isolé (forme auto-délimitée sauf le dernier).
//! Sortie planaire flottante à 48 kHz, ordre des canaux WAVE, gain de sortie appliqué.
//! Un paquet indécodable est remplacé par un masquage de même durée ; un paquet perdu
//! peut être reconstruit à partir de la redondance (LBRR) du paquet suivant (FEC).

use super::opus_frame_decoder::{InvalidPacket, MAX_PACKET_SAMPLES, OpusFrameDecoder};
use super::opus_header::OpusHeader;
use super::opus_packet::{OpusToc, packet_duration, parse_packet};
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat};
use std::io;

pub(crate) struct OpusDecoder {
    spec: AudioSpec,
    streams: Vec<OpusFrameDecoder>,
    coupled: usize,
    /// Pour chaque plan de sortie : (flux, canal dans le flux) ou `None` (silence).
    sources: Vec<Option<(usize, usize)>>,
    gain: f32,
    stream_buffer: Vec<f32>,
    output: Vec<Vec<f32>>,
    /// Durée du dernier paquet, reprise pour masquer un paquet illisible.
    last_duration: usize,
    /// Trames de flux reconstruites par la FEC depuis la création (diagnostic).
    recovered: u64,
}

/// Durée masquée pour une perte de `duration` échantillons : multiple de 2,5 ms, au plus
/// un paquet de 120 ms.
fn lost_size(duration: usize) -> usize {
    duration.div_ceil(120).saturating_mul(120).clamp(120, MAX_PACKET_SAMPLES)
}

impl OpusDecoder {
    pub(crate) fn new(header: &OpusHeader) -> Self {
        let streams = (0..header.streams)
            .map(|stream| OpusFrameDecoder::new(if stream < header.coupled { 2 } else { 1 }))
            .collect();
        let sources = header
            .output_order()
            .into_iter()
            .map(|channel| {
                let index = usize::from(header.mapping[channel]);
                if index == 255 {
                    None
                } else if index < 2 * header.coupled {
                    Some((index / 2, index % 2))
                } else {
                    Some((index - header.coupled, 0))
                }
            })
            .collect();
        // Gain : 10^(g / (20 × 256)) calculé comme la référence (exp2 en flottant).
        let gain = if header.output_gain == 0 {
            1.0
        } else {
            #[allow(clippy::excessive_precision)]
            let exponent = 6.488_140_81e-4_f32 * f32::from(header.output_gain);
            (std::f64::consts::LN_2 * f64::from(exponent)).exp() as f32
        };
        Self {
            spec: AudioSpec { sample_rate: 48000, channels: header.channels as u16, format: SampleFormat::Float },
            streams,
            coupled: header.coupled,
            sources,
            gain,
            stream_buffer: vec![0.0; 2 * MAX_PACKET_SAMPLES],
            output: vec![vec![0.0; MAX_PACKET_SAMPLES]; header.channels],
            last_duration: 960,
            recovered: 0,
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    pub(crate) fn reset(&mut self) {
        for stream in &mut self.streams {
            stream.reset();
        }
    }

    /// N'applique pas l'inversion de phase de la stéréo d'intensité (RFC 8251, section 10).
    #[allow(dead_code)]
    pub(crate) fn set_phase_inversion_disabled(&mut self, disabled: bool) {
        for stream in &mut self.streams {
            stream.set_phase_inversion_disabled(disabled);
        }
    }

    /// Intervalle final combiné des flux (contrôle de conformité).
    #[allow(dead_code)]
    pub(crate) fn final_range(&self) -> u32 {
        self.streams.iter().fold(0, |range, stream| range ^ stream.final_range())
    }

    /// Décode un paquet ; rend le nombre d'échantillons par canal (0 pour un paquet vide).
    pub(crate) fn decode(&mut self, packet: &[u8]) -> usize {
        if packet.is_empty() {
            return 0;
        }
        match self.decode_streams(packet) {
            Ok(samples) => {
                self.last_duration = samples;
                samples
            }
            Err(InvalidPacket) => {
                let duration = match packet_duration(packet) {
                    0 => self.last_duration,
                    duration => duration,
                };
                self.conceal(duration)
            }
        }
    }

    /// Masque `duration` échantillons (paquet perdu ou illisible), arrondis au multiple de
    /// 2,5 ms supérieur ; rend la durée produite.
    pub(crate) fn conceal(&mut self, duration: usize) -> usize {
        let duration = lost_size(duration);
        for stream in 0..self.streams.len() {
            self.streams[stream].conceal(&mut self.stream_buffer, duration);
            self.scatter(stream, duration);
        }
        self.apply_gain(duration);
        duration
    }

    /// Paquet perdu, de la durée du précédent, reconstruit avec la redondance de
    /// `next_packet` (le paquet reçu après la perte, à décoder ensuite normalement).
    /// Rend le nombre d'échantillons par canal.
    #[allow(dead_code)]
    pub(crate) fn decode_with_fec(&mut self, next_packet: &[u8]) -> usize {
        self.conceal_with_fec(self.last_duration, next_packet)
    }

    /// Perte de `duration` échantillons (arrondis au multiple de 2,5 ms supérieur) suivie de
    /// `next_packet` : la fin est reconstruite, flux par flux, par la FEC quand le paquet en
    /// porte, le reste est masqué. Rend la durée produite.
    pub(crate) fn conceal_with_fec(&mut self, duration: usize, next_packet: &[u8]) -> usize {
        let duration = lost_size(duration);
        let count = self.streams.len();
        let mut data = Some(next_packet);
        for stream in 0..count {
            let decoder = &mut self.streams[stream];
            match data {
                Some(packet) if !packet.is_empty() => {
                    let (consumed, recovered) =
                        decoder.decode_fec(packet, &mut self.stream_buffer, duration, stream + 1 < count);
                    data = consumed.map(|consumed| &packet[consumed.min(packet.len())..]);
                    self.recovered += u64::from(recovered);
                }
                _ => decoder.conceal(&mut self.stream_buffer, duration),
            }
            self.scatter(stream, duration);
        }
        self.apply_gain(duration);
        self.last_duration = duration;
        duration
    }

    /// Trames de flux reconstruites par la FEC depuis la création.
    #[allow(dead_code)]
    pub(crate) fn recovered_frames(&self) -> u64 {
        self.recovered
    }

    /// Durée d'un paquet bien formé (structure de chaque flux, durées concordantes), sans
    /// le décoder ; `None` pour un paquet vide ou illisible.
    pub(crate) fn readable_duration(&self, packet: &[u8]) -> Option<usize> {
        let count = self.streams.len();
        if packet.len() < 2 * count - 1 {
            return None;
        }
        let mut data = packet;
        let mut duration = None;
        for stream in 0..count {
            let &toc = data.first()?;
            let frames = parse_packet(data, stream + 1 < count)?;
            let samples = frames.count * OpusToc::parse(toc).frame_size;
            if samples == 0 || samples > MAX_PACKET_SAMPLES || duration.is_some_and(|size| size != samples) {
                return None;
            }
            duration = Some(samples);
            data = &data[frames.packet_len.min(data.len())..];
        }
        duration
    }

    fn decode_streams(&mut self, packet: &[u8]) -> Result<usize, InvalidPacket> {
        let count = self.streams.len();
        if packet.len() < 2 * count - 1 {
            return Err(InvalidPacket);
        }
        let mut data = packet;
        let mut frame_size = MAX_PACKET_SAMPLES;
        for stream in 0..count {
            if data.is_empty() {
                return Err(InvalidPacket);
            }
            let last = stream + 1 == count;
            let (samples, consumed) =
                self.streams[stream].decode_packet(data, &mut self.stream_buffer, frame_size, !last)?;
            if stream > 0 && samples != frame_size || samples == 0 {
                return Err(InvalidPacket);
            }
            frame_size = samples;
            data = &data[consumed.min(data.len())..];
            self.scatter(stream, samples);
        }
        self.apply_gain(frame_size);
        Ok(frame_size)
    }

    /// Recopie la sortie entrelacée du flux `stream` dans les plans qui en dépendent.
    fn scatter(&mut self, stream: usize, samples: usize) {
        let channels = if stream < self.coupled { 2 } else { 1 };
        for (plane, source) in self.output.iter_mut().zip(&self.sources) {
            match *source {
                Some((index, channel)) if index == stream => {
                    for (out, frame) in plane[..samples].iter_mut().zip(self.stream_buffer.chunks_exact(channels)) {
                        *out = frame[channel];
                    }
                }
                None if stream == 0 => plane[..samples].fill(0.0),
                _ => {}
            }
        }
    }

    fn apply_gain(&mut self, samples: usize) {
        if self.gain != 1.0 {
            for plane in &mut self.output {
                for value in &mut plane[..samples] {
                    *value *= self.gain;
                }
            }
        }
    }

    pub(crate) fn block(&self, frames: usize) -> AudioBlock<'_> {
        AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Float(&self.output) }
    }

    /// Décale le début du dernier bloc rendu de `skip` échantillons.
    pub(crate) fn discard_front(&mut self, skip: usize, frames: usize) {
        for plane in &mut self.output {
            plane.copy_within(skip..frames, 0);
        }
    }
}

/// Décodeur de paquets pour les conteneurs qui rognent eux-mêmes (MPEG-4 : liste d'éditions).
impl PacketDecoder for OpusDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frames = OpusDecoder::decode(self, packet);
        Ok(self.block(frames))
    }

    fn reset(&mut self) {
        OpusDecoder::reset(self);
    }

    fn conceal(&mut self, frames: usize, next: Option<&[u8]>) -> Option<AudioBlock<'_>> {
        let frames = if frames == 0 { self.last_duration } else { frames.min(MAX_PACKET_SAMPLES) };
        let produced = match next {
            Some(next) => self.conceal_with_fec(frames, next),
            None => OpusDecoder::conceal(self, frames),
        };
        Some(self.block(frames.min(produced)))
    }

    fn is_readable(&self, packet: &[u8]) -> bool {
        self.readable_duration(packet).is_some()
    }
}

#[cfg(test)]
#[path = "opus_decoder_tests.rs"]
mod tests;
