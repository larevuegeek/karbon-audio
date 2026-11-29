//! Décodeur d'un fichier MPEG-4 : paquets du lecteur de conteneur, décodés par le codec.
//!
//! Positions exprimées en échantillons « bruts » (tous les paquets décodés) ; en mode sans
//! blanc, la fenêtre [début, fin) issue de la liste d'éditions ou d'iTunSMPB retire le délai
//! et le remplissage de l'encodeur, et la position 0 visible correspond au début de fenêtre.
//!
//! Un paquet illisible (vide ou mal formé) d'un codec qui sait masquer (Opus) est remplacé
//! par un masquage de sa durée, reconstruit avec la redondance du paquet suivant (FEC).

use super::mpeg4_packet_decoder::{default_skip, open_packet_decoder};
use crate::decoder::{
    AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, PacketDecoder, ReadSeek,
    SampleFormat, invalid_data, unsupported,
};
use crate::source::format::mpeg4::{Mpeg4Reader, Mpeg4Track};
use std::io;

pub struct Mpeg4Decoder {
    reader: Mpeg4Reader,
    decoder: Box<dyn PacketDecoder>,
    spec: AudioSpec,
    timescale: u32,
    preroll: u32,
    /// Fenêtre rendue, en échantillons bruts ; `end` vaut `u64::MAX` sans limite connue.
    start: u64,
    end: u64,
    total: u64,
    /// Rien n'est rendu avant cet échantillon brut (début de fenêtre ou cible d'un déplacement).
    skip_until: u64,
    /// Tampons des blocs entamés par le début : alloués une fois, réutilisés.
    trimmed_int: Vec<Vec<i32>>,
    trimmed_float: Vec<Vec<f32>>,
    decode_errors: u64,
    concealed: u64,
}

/// Conversion d'une durée de l'échelle `from` vers l'échelle `to`.
fn rescale(value: u64, to: u32, from: u32) -> u64 {
    if to == from || from == 0 {
        return value;
    }
    (u128::from(value) * u128::from(to) / u128::from(from)).min(u128::from(u64::MAX)) as u64
}

/// Fenêtre sans blanc [début, fin) en échantillons bruts à la fréquence `rate`, ou `None`
/// si le fichier n'annonce ni délai ni remplissage. `total` : durée brute de la piste.
pub(crate) fn gapless_window(
    track: &Mpeg4Track,
    rate: u32,
    total: u64,
) -> Option<(u64, u64)> {
    let smpb = track
        .smpb
        .filter(|smpb| smpb.delay > 0 || smpb.padding > 0 || smpb.length > 0);
    if let Some(edit) = track.edit {
        let start = rescale(edit.media_time, rate, track.timescale);
        let length = match edit.movie_timescale {
            0 => total.saturating_sub(start),
            _ if edit.duration == 0 => total.saturating_sub(start),
            scale => rescale(edit.duration, rate, scale),
        };
        if start > 0 || start.saturating_add(length) < total {
            // iTunSMPB, à l'échantillon près, l'emporte sur une durée arrondie au film.
            let length = match smpb {
                Some(smpb) if smpb.delay == start && smpb.length > 0 => smpb.length,
                _ => length,
            };
            let start = start.min(total);
            return Some((start, start.saturating_add(length).min(total)));
        }
    }
    let smpb = smpb?;
    let start = smpb.delay.min(total);
    let end = match smpb.length {
        0 => total.saturating_sub(smpb.padding),
        length => smpb.delay.saturating_add(length),
    };
    Some((start, end.clamp(start, total)))
}

impl Mpeg4Decoder {
    pub fn from_source(source: Box<dyn ReadSeek>, options: DecoderOptions) -> io::Result<Self> {
        Self::from_reader(Mpeg4Reader::open(source)?, options)
    }

    /// Même décodage pour une piste décrite par un autre conteneur de paquets (CAF).
    pub(crate) fn from_reader(mut reader: Mpeg4Reader, options: DecoderOptions) -> io::Result<Self> {
        let (decoder, preroll) = open_packet_decoder(&mut reader)?;
        let track = reader.track();
        let spec = decoder.spec();
        let timescale = track.timescale;
        let raw_total = rescale(track.table.duration(), spec.sample_rate, timescale);
        let (start, end) = match options.gapless {
            true => gapless_window(track, spec.sample_rate, raw_total)
                .unwrap_or((default_skip(track).min(raw_total), u64::MAX)),
            false => (0, u64::MAX),
        };
        let total = end.min(raw_total).saturating_sub(start);
        let channels = usize::from(spec.channels);
        Ok(Self {
            preroll,
            reader,
            decoder,
            spec,
            timescale,
            start,
            end,
            total,
            skip_until: start,
            trimmed_int: vec![Vec::new(); channels],
            trimmed_float: vec![Vec::new(); channels],
            decode_errors: 0,
            concealed: 0,
        })
    }

    /// Paquets ignorés car indécodables (corrompus).
    #[cfg(test)]
    pub fn decode_errors(&self) -> u64 {
        self.decode_errors
    }

    /// Paquets illisibles remplacés par un masquage (avec FEC si possible).
    #[allow(dead_code)]
    pub fn concealed_packets(&self) -> u64 {
        self.concealed
    }
}

/// Bloc vide (paquet ignoré), au format annoncé.
fn empty_block<'a>(spec: AudioSpec, int: &'a [Vec<i32>], float: &'a [Vec<f32>]) -> AudioBlock<'a> {
    AudioBlock {
        spec,
        frames: 0,
        planes: match spec.format {
            SampleFormat::Float => AudioPlanes::Float(float),
            _ => AudioPlanes::Int(int),
        },
    }
}

/// Copie les échantillons [from, to) des plans d'un bloc.
fn copy_planes<T: Copy>(source: &[Vec<T>], target: &mut [Vec<T>], from: usize, to: usize) {
    for (target, source) in target.iter_mut().zip(source) {
        target.clear();
        target.extend_from_slice(&source[from..to]);
    }
}

impl AudioDecoder for Mpeg4Decoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.total)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let (rate, timescale) = (self.spec.sample_rate, self.timescale);
        let (data, first, last) = loop {
            let Some(packet) = self.reader.next_packet()? else {
                return Ok(None);
            };
            let first = rescale(packet.time, rate, timescale);
            if first >= self.end {
                return Ok(None);
            }
            let last = rescale(
                packet.time.saturating_add(u64::from(packet.duration)),
                rate,
                timescale,
            );
            if first < self.skip_until && last <= self.skip_until {
                // Paquet entièrement avant la position : décodé pour l'état seulement.
                let _ = self.decoder.decode(packet.data);
                continue;
            }
            break (packet.data, first, last);
        };
        let decoded = if self.decoder.is_readable(data) {
            self.decoder.decode(data)
        } else {
            // Paquet illisible : masqué sur sa durée avec la redondance du suivant, puis le
            // lecteur revient au suivant pour le décoder normalement.
            let position = self.reader.position();
            let next = self.reader.next_packet().ok().flatten().map(|packet| packet.data);
            let frames = usize::try_from(last - first).unwrap_or(usize::MAX);
            let block = if frames == 0 { None } else { self.decoder.conceal(frames, next) };
            self.reader.seek_to_packet(position);
            self.concealed += u64::from(block.is_some());
            block.ok_or_else(|| invalid_data("Paquet MPEG-4 illisible"))
        };
        let block = match decoded {
            Ok(block) => block,
            Err(_) => {
                // Paquet corrompu : ignoré, comme le font libFLAC et Symphonia.
                self.decode_errors += 1;
                return Ok(Some(empty_block(
                    self.spec,
                    &self.trimmed_int,
                    &self.trimmed_float,
                )));
            }
        };
        let frames = block.frames as u64;
        let from = self.skip_until.saturating_sub(first).min(frames) as usize;
        let to = (self.end.saturating_sub(first).min(frames) as usize).max(from);
        if from == 0 {
            return Ok(Some(AudioBlock {
                frames: to,
                ..block
            }));
        }
        let planes = match block.planes {
            AudioPlanes::Int(planes) => {
                copy_planes(planes, &mut self.trimmed_int, from, to);
                AudioPlanes::Int(&self.trimmed_int)
            }
            AudioPlanes::Float(planes) => {
                copy_planes(planes, &mut self.trimmed_float, from, to);
                AudioPlanes::Float(&self.trimmed_float)
            }
            AudioPlanes::Dsd(_) => return Err(unsupported("DSD dans MPEG-4")),
        };
        Ok(Some(AudioBlock {
            spec: block.spec,
            frames: to - from,
            planes,
        }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.total);
        let raw = target.saturating_add(self.start);
        let time = rescale(raw, self.timescale, self.spec.sample_rate);
        let index = self.reader.packet_at_time(time);
        let first = index.saturating_sub(self.preroll);
        self.reader.seek_to_packet(first);
        // Depuis le premier paquet : décodeur neuf, rendu identique au décodage linéaire.
        if first == 0 {
            self.decoder.restart();
        } else {
            self.decoder.reset();
        }
        self.skip_until = raw;
        Ok(target)
    }
}
