//! Trame WavPack : les blocs d'un même instant, chacun portant un ou deux canaux dans
//! l'ordre du masque WAVE, décodés dans des plans communs. Un bloc illisible ou dont la
//! somme de contrôle est fausse est signalé ; illisible, ses canaux sont rendus muets.

use super::wavpack_block_decoder::{BlockDecoder, BlockOutput};
use crate::decoder::{AudioPlanes, AudioSpec, SampleFormat};
use crate::source::format::wavpack::{BlockHeader, StreamFormat, StreamInfo};

/// Silence DSD : motif alterné de densité 1/2.
const DSD_SILENCE: u8 = 0x69;

enum Planes {
    Int(Vec<Vec<i32>>),
    Float(Vec<Vec<f32>>),
    Dsd(Vec<Vec<u8>>),
}

pub(crate) struct FrameDecoder {
    spec: AudioSpec,
    block: BlockDecoder,
    planes: Planes,
}

/// Résultat d'une trame : échantillons par canal (bits en DSD) et intégrité.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameOutcome {
    pub frames: usize,
    pub corrupt: bool,
}

impl FrameDecoder {
    pub(crate) fn new(info: &StreamInfo) -> Self {
        let channels = usize::from(info.channels);
        let (format, planes) = match info.format {
            StreamFormat::Int { bytes } => (SampleFormat::Int { bits: bytes * 8 }, Planes::Int(vec![Vec::new(); channels])),
            StreamFormat::Float => (SampleFormat::Float, Planes::Float(vec![Vec::new(); channels])),
            StreamFormat::Dsd => (SampleFormat::Dsd, Planes::Dsd(vec![Vec::new(); channels])),
        };
        Self {
            spec: AudioSpec { sample_rate: info.sample_rate, channels: info.channels, format },
            block: BlockDecoder::default(),
            planes,
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    pub(crate) fn planes(&self) -> AudioPlanes<'_> {
        match &self.planes {
            Planes::Int(planes) => AudioPlanes::Int(planes),
            Planes::Float(planes) => AudioPlanes::Float(planes),
            Planes::Dsd(planes) => AudioPlanes::Dsd(planes),
        }
    }

    /// Décode les blocs d'une trame (tous de même durée que le premier).
    pub(crate) fn decode<'a>(&mut self, blocks: impl Iterator<Item = (BlockHeader, &'a [u8])>) -> FrameOutcome {
        let mut blocks = blocks.peekable();
        let Some(samples) = blocks.peek().map(|(header, _)| header.block_samples as usize) else {
            return FrameOutcome { frames: 0, corrupt: true };
        };
        self.resize(samples);
        let channels = usize::from(self.spec.channels);
        let mut channel = 0;
        let mut corrupt = false;
        for (header, data) in blocks {
            let count = usize::from(header.channels());
            if channel + count > channels || header.block_samples as usize != samples {
                corrupt = true;
                break;
            }
            let range = channel..channel + count;
            let output = match &mut self.planes {
                Planes::Int(planes) => BlockOutput::Int(&mut planes[range.clone()]),
                Planes::Float(planes) => BlockOutput::Float(&mut planes[range.clone()]),
                Planes::Dsd(planes) => BlockOutput::Dsd(&mut planes[range.clone()]),
            };
            match self.block.decode(&header, data, output) {
                Ok(valid) => corrupt |= !valid,
                Err(_) => {
                    corrupt = true;
                    self.silence(range, samples);
                }
            }
            channel += count;
        }
        if channel < channels {
            corrupt = true;
            self.silence(channel..channels, samples);
        }
        let frames = if matches!(self.planes, Planes::Dsd(_)) { samples * 8 } else { samples };
        FrameOutcome { frames, corrupt }
    }

    fn resize(&mut self, samples: usize) {
        match &mut self.planes {
            Planes::Int(planes) => planes.iter_mut().for_each(|plane| plane.resize(samples, 0)),
            Planes::Float(planes) => planes.iter_mut().for_each(|plane| plane.resize(samples, 0.0)),
            Planes::Dsd(planes) => planes.iter_mut().for_each(|plane| plane.resize(samples, DSD_SILENCE)),
        }
    }

    fn silence(&mut self, channels: std::ops::Range<usize>, samples: usize) {
        match &mut self.planes {
            Planes::Int(planes) => planes[channels].iter_mut().for_each(|plane| plane[..samples].fill(0)),
            Planes::Float(planes) => planes[channels].iter_mut().for_each(|plane| plane[..samples].fill(0.0)),
            Planes::Dsd(planes) => planes[channels].iter_mut().for_each(|plane| plane[..samples].fill(DSD_SILENCE)),
        }
    }

    /// Retire les `count` premiers échantillons (octets en DSD) des `samples` décodés.
    pub(crate) fn discard_front(&mut self, count: usize, samples: usize) {
        match &mut self.planes {
            Planes::Int(planes) => planes.iter_mut().for_each(|plane| plane.copy_within(count..samples, 0)),
            Planes::Float(planes) => planes.iter_mut().for_each(|plane| plane.copy_within(count..samples, 0)),
            Planes::Dsd(planes) => planes.iter_mut().for_each(|plane| plane.copy_within(count..samples, 0)),
        }
    }
}
