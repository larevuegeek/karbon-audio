//! Décodeur réduit en stéréo (ITU-R BS.775) ou en mono : pour un client qui n'accepte pas
//! le multicanal (flux transcodé vers un lecteur réseau stéréo, une application `stereo`).
//!
//! Les échantillons sortent en flottants normalisés ; le DSD doit être converti en PCM
//! avant (`transcoder::DsdPcmDecoder`).

use super::downmix::{downmix_stereo, stereo_coefficients};
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};
use std::io;

pub struct DownmixedDecoder {
    inner: Box<dyn AudioDecoder>,
    spec: AudioSpec,
    coefficients: Vec<(f32, f32)>,
    /// Source en flottants, un plan par canal.
    source: Vec<Vec<f32>>,
    /// Gauche, droite (ou le seul canal mono en premier).
    mixed: [Vec<f32>; 2],
}

impl DownmixedDecoder {
    /// Réduit `inner` à `channels` canaux (1 ou 2) ; la source doit en avoir plus.
    pub fn new(inner: Box<dyn AudioDecoder>, channels: u16) -> io::Result<Self> {
        let source = inner.spec();
        if source.format == SampleFormat::Dsd {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Réduction de canaux : source PCM attendue (convertir le DSD d'abord)"));
        }
        if !(1..=2).contains(&channels) || source.channels <= channels {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Réduction de canaux : vers 1 ou 2 canaux, depuis davantage"));
        }
        Ok(Self {
            spec: AudioSpec { channels, format: SampleFormat::Float, ..source },
            coefficients: stereo_coefficients(usize::from(source.channels)),
            source: vec![Vec::new(); usize::from(source.channels)],
            mixed: [Vec::new(), Vec::new()],
            inner,
        })
    }
}

impl AudioDecoder for DownmixedDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.inner.total_frames()
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.inner.estimated_total_frames()
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let Some(block) = self.inner.next_block()? else { return Ok(None) };
        let frames = block.frames;
        for (channel, plane) in self.source.iter_mut().enumerate() {
            plane.clear();
            match block.planes {
                AudioPlanes::Int(planes) => {
                    let bits = if let SampleFormat::Int { bits } = block.spec.format { bits } else { 32 };
                    let scale = 1.0 / (1u64 << (bits - 1)) as f32;
                    plane.extend(planes[channel][..frames].iter().map(|&sample| sample as f32 * scale));
                }
                AudioPlanes::Float(planes) => plane.extend_from_slice(&planes[channel][..frames]),
                AudioPlanes::Dsd(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "Bloc DSD inattendu")),
            }
        }
        downmix_stereo(&self.source, frames, &self.coefficients, &mut self.mixed);
        let planes: &[Vec<f32>] = if self.spec.channels == 1 {
            // Mono : moyenne de la réduction stéréo.
            let [left, right] = &mut self.mixed;
            left.iter_mut().zip(right.iter()).for_each(|(sum, other)| *sum = (*sum + other) * 0.5);
            &self.mixed[..1]
        } else {
            &self.mixed
        };
        Ok(Some(AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Float(planes) }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        self.inner.seek(frame)
    }

    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        self.inner.seek_near(frame)
    }
}
