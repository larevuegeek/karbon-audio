//! Décodeur PCM vu à travers l'égaliseur : blocs flottants filtrés, mêmes positions.
//! Sert au transcodage (flux HTTP égalisé). Un décodeur DSD doit d'abord être converti en
//! PCM (`DsdPcmDecoder`).

use super::equalizer::Equalizer;
use super::equalizer_settings::EqualizerSettings;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};
use std::io;

pub struct EqualizedDecoder {
    inner: Box<dyn AudioDecoder>,
    equalizer: Equalizer,
    spec: AudioSpec,
    planes: Vec<Vec<f32>>,
}

impl EqualizedDecoder {
    pub fn new(inner: Box<dyn AudioDecoder>, settings: &EqualizerSettings) -> io::Result<Self> {
        settings.validate()?;
        let source = inner.spec();
        if source.format == SampleFormat::Dsd {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Égaliseur : source PCM attendue (convertir le DSD d'abord)"));
        }
        let channels = usize::from(source.channels);
        Ok(Self {
            equalizer: Equalizer::new(settings, source.sample_rate, channels),
            spec: AudioSpec { format: SampleFormat::Float, ..source },
            planes: vec![Vec::new(); channels],
            inner,
        })
    }

    /// Préampli appliqué (automatique compris), en dB.
    pub fn preamp_db(&self) -> f64 {
        self.equalizer.preamp_db()
    }
}

impl AudioDecoder for EqualizedDecoder {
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
        for (channel, plane) in self.planes.iter_mut().enumerate() {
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
        self.equalizer.process_planes(&mut self.planes, frames);
        Ok(Some(AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Float(&self.planes) }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let reached = self.inner.seek(frame)?;
        self.equalizer.reset();
        Ok(reached)
    }

    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        let reached = self.inner.seek_near(frame)?;
        self.equalizer.reset();
        Ok(reached)
    }
}
