//! Décodeur d'un flux AC-3 / E-AC-3 brut (.ac3, .eac3) ou contenu dans un WAVE (format
//! 0x2000 ou SPDIF) : unités d'accès successives, masquage des trames abîmées et
//! déplacement exact à l'échantillon.
//!
//! Ligne de temps : l'échantillon 0 est le premier de la première unité ; chaque unité lue
//! occupe sa durée, même masquée (comme FFmpeg, aucun délai de codeur n'est retiré).
//! Déplacement : index clairsemé des positions déjà vues, parcours des seuls en-têtes
//! jusqu'à la cible, puis décodage d'une unité de plus en amont pour reconstituer le
//! recouvrement des fenêtres. Le bruit de dither suit la position du générateur : après un
//! déplacement il diffère de celui d'un décodage linéaire (la norme le laisse libre).
//!
//! Durée : le flux ne l'annonce pas, elle est estimée d'après la taille moyenne des premières
//! unités (juste à débit fixe, cas de l'AC-3).

use super::ac3_frame_decoder::Ac3FrameDecoder;
use super::ac3_stream_reader::Ac3StreamReader;
use super::ac3_wave::find_wave_data;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, invalid_data};
use std::io::{self, Seek, SeekFrom};

/// Écart minimal, en échantillons, entre deux entrées de l'index de déplacement.
const INDEX_STEP: u64 = 16 * 1536;
/// Unités dont l'en-tête est lu à l'ouverture pour estimer la durée.
const ESTIMATE_UNITS: usize = 32;

pub struct Ac3Decoder {
    reader: Ac3StreamReader,
    frame: Ac3FrameDecoder,
    /// Premier échantillon de la prochaine unité lue.
    stream_position: u64,
    /// Rien n'est rendu avant cet échantillon (déplacement).
    output_from: u64,
    /// (position dans le fichier, premier échantillon), croissant.
    index: Vec<(u64, u64)>,
    trimmed: Vec<Vec<f32>>,
    finished: bool,
    estimated: Option<u64>,
}

/// Durée d'après l'écart moyen des premières unités ; exacte si le flux s'y termine.
fn estimate_frames(reader: &mut Ac3StreamReader, start: u64, end: u64) -> io::Result<Option<u64>> {
    reader.reposition(start)?;
    let Some((first, header)) = reader.skip_unit()? else { return Ok(None) };
    let unit = header.samples() as u64;
    // Échantillons des unités situées avant `last`, puis durée de celle-ci.
    let (mut last, mut before, mut current) = (first, 0, unit);
    for _ in 1..ESTIMATE_UNITS {
        let Some((offset, header)) = reader.skip_unit()? else { return Ok(Some(before + current)) };
        (last, before, current) = (offset, before + current, header.samples() as u64);
    }
    let units = before as f64 / unit as f64 * (end - first) as f64 / (last - first) as f64;
    Ok(Some(units.round() as u64 * unit))
}

impl Ac3Decoder {
    /// Flux brut : tout le fichier.
    pub fn from_source(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let end = source.seek(SeekFrom::End(0))?;
        Self::from_range(source, 0, end)
    }

    /// Flux contenu dans le chunk `data` d'un WAVE.
    pub fn from_wave(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let (start, end) = find_wave_data(&mut source)?;
        Self::from_range(source, start, end)
    }

    fn from_range(source: Box<dyn ReadSeek>, start: u64, end: u64) -> io::Result<Self> {
        let mut reader = Ac3StreamReader::open(source, start, end)?;
        // Configuration de sortie : première unité saine.
        let mut frame = None;
        for _ in 0..64 {
            let Some((info, unit)) = reader.next_unit()? else { break };
            if !info.damaged
                && let Ok(decoder) = Ac3FrameDecoder::from_unit(unit)
            {
                frame = Some(decoder);
                break;
            }
        }
        let frame = frame.ok_or_else(|| invalid_data("Aucune trame AC-3 décodable"))?;
        let estimated = estimate_frames(&mut reader, start, end)?;
        reader.reposition(start)?;
        let channels = usize::from(frame.spec().channels);
        Ok(Self {
            index: vec![(reader.data_start(), 0)],
            reader,
            frame,
            stream_position: 0,
            output_from: 0,
            trimmed: vec![Vec::with_capacity(1536); channels],
            finished: false,
            estimated,
        })
    }

    /// Applique la compression dynamique du flux (0 : ignorée, par défaut ; 1 : complète).
    #[cfg(test)]
    pub fn set_dynamic_range_scale(&mut self, scale: f32) {
        self.frame.set_dynamic_range_scale(scale);
    }

    fn remember(&mut self, offset: u64, sample: u64) {
        let last = self.index.last().map_or(0, |&(_, sample)| sample);
        if sample >= last + INDEX_STEP {
            self.index.push((offset, sample));
        }
    }
}

impl AudioDecoder for Ac3Decoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        None
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.estimated
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let rate = self.frame.spec().sample_rate;
        loop {
            if self.finished {
                return Ok(None);
            }
            let Some((info, unit)) = self.reader.next_unit()? else {
                self.finished = true;
                return Ok(None);
            };
            let sample = self.stream_position;
            let samples = info.header.samples();
            self.stream_position += samples as u64;
            let produced = if info.damaged || info.header.sample_rate != rate {
                self.frame.conceal(samples)
            } else {
                match self.frame.decode(unit) {
                    Ok(produced) => produced,
                    Err(_) => self.frame.conceal(samples),
                }
            };
            self.remember(info.offset, sample);
            let end = sample + produced as u64;
            if end <= self.output_from {
                continue;
            }
            let start = self.output_from.saturating_sub(sample) as usize;
            let spec = self.frame.spec();
            if start == 0 {
                return Ok(Some(AudioBlock {
                    spec,
                    frames: produced,
                    planes: AudioPlanes::Float(self.frame.planes()),
                }));
            }
            for (target, plane) in self.trimmed.iter_mut().zip(self.frame.planes()) {
                target.clear();
                target.extend_from_slice(&plane[start..produced]);
            }
            return Ok(Some(AudioBlock {
                spec,
                frames: produced - start,
                planes: AudioPlanes::Float(&self.trimmed),
            }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        // Partir de l'entrée de l'index précédant la cible, puis parcourir les en-têtes.
        let found = self.index.partition_point(|&(_, sample)| sample <= frame);
        let (offset, sample) = self.index[found.saturating_sub(1)];
        self.reader.reposition(offset)?;
        let mut previous: Option<(u64, u64)> = None;
        let mut position = sample;
        let target = loop {
            let Some((offset, header)) = self.reader.skip_unit()? else {
                break None;
            };
            let samples = header.samples() as u64;
            self.remember(offset, position);
            if frame < position + samples {
                break Some(((offset, position), previous));
            }
            previous = Some((offset, position));
            position += samples;
        };
        self.frame.reset();
        match target {
            Some((current, previous)) => {
                // Une unité en amont reconstitue le recouvrement de la transformée.
                let (offset, sample) = previous.unwrap_or(current);
                self.reader.reposition(offset)?;
                self.stream_position = sample;
                self.output_from = frame;
                self.finished = false;
                Ok(frame)
            }
            None => {
                self.finished = true;
                self.stream_position = position;
                self.output_from = position;
                Ok(position)
            }
        }
    }
}

#[cfg(test)]
#[path = "ac3_decoder_tests.rs"]
mod tests;
