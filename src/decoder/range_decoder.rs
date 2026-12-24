//! Décodeur borné à une plage du fichier (piste d'une feuille CUE) : durée, positions et
//! fin propres à la piste. Le début est atteint à l'échantillon près, donc deux pistes
//! voisines s'enchaînent sans blanc ; le DSD reste en DSD.

use super::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, SampleFormat, TrackId, TrackRange, open_audio_track};
use crate::tags::Tags;
use std::io;
use std::path::Path;

pub struct RangeDecoder {
    inner: Box<dyn AudioDecoder>,
    start: u64,
    /// `None` : jusqu'à la fin du fichier.
    len: Option<u64>,
    /// Position du prochain bloc de `inner`, depuis le début de la plage (négative avant).
    position: i64,
    ints: Vec<Vec<i32>>,
    floats: Vec<Vec<f32>>,
    bytes: Vec<Vec<u8>>,
}

/// Ouvre `path` borné à `range`, placé au début de la plage.
pub fn open_audio_range(path: impl AsRef<Path>, range: TrackRange, options: DecoderOptions) -> io::Result<RangeDecoder> {
    RangeDecoder::new(open_audio_track(path, TrackId::WHOLE, options)?, range)
}

impl RangeDecoder {
    /// Borne `inner` à `range` et se place à son début.
    pub fn new(inner: Box<dyn AudioDecoder>, range: TrackRange) -> io::Result<Self> {
        let spec = inner.spec();
        let (mut start, mut len) = range.samples(spec.sample_rate);
        if spec.format == SampleFormat::Dsd {
            // Le DSD se lit par octets de huit échantillons.
            let end = len.map(|len| (start + len) & !7);
            start &= !7;
            len = end.map(|end| end - start);
        }
        if inner.total_frames().is_some_and(|total| start >= total) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Plage au-delà de la fin du fichier"));
        }
        let mut decoder = Self { inner, start, len, position: 0, ints: Vec::new(), floats: Vec::new(), bytes: Vec::new() };
        if start > 0 {
            decoder.seek(0)?;
        }
        Ok(decoder)
    }

    fn bounded(&self, total: Option<u64>) -> Option<u64> {
        match (total.map(|total| total.saturating_sub(self.start)), self.len) {
            (Some(left), Some(len)) => Some(left.min(len)),
            (left, len) => left.or(len),
        }
    }

    fn landed(&mut self, reached: u64) -> u64 {
        self.position = reached as i64 - self.start as i64;
        self.position.max(0) as u64
    }
}

impl AudioDecoder for RangeDecoder {
    fn spec(&self) -> AudioSpec {
        self.inner.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        self.bounded(self.inner.total_frames())
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.bounded(self.inner.estimated_total_frames())
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let Self { inner, len, position, ints, floats, bytes, .. } = self;
        loop {
            if len.is_some_and(|len| *position >= len as i64) {
                return Ok(None);
            }
            let Some(block) = inner.next_block()? else { return Ok(None) };
            let (first, frames) = (*position, block.frames as i64);
            *position += frames;
            let skip = (-first).clamp(0, frames);
            let end = len.map_or(frames, |len| (len as i64 - first).min(frames));
            if end <= skip {
                continue;
            }
            let kept = (end - skip) as usize;
            let planes = match block.planes {
                AudioPlanes::Int(planes) => AudioPlanes::Int(keep(planes, ints, skip as usize, kept)),
                AudioPlanes::Float(planes) => AudioPlanes::Float(keep(planes, floats, skip as usize, kept)),
                AudioPlanes::Dsd(planes) => AudioPlanes::Dsd(keep(planes, bytes, skip as usize / 8, kept.div_ceil(8))),
            };
            return Ok(Some(AudioBlock { spec: block.spec, frames: kept, planes }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let frame = self.len.map_or(frame, |len| frame.min(len));
        let reached = self.inner.seek(self.start + frame)?;
        Ok(self.landed(reached))
    }

    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        let frame = self.len.map_or(frame, |len| frame.min(len));
        let reached = self.inner.seek_near(self.start + frame)?;
        Ok(self.landed(reached))
    }

    fn take_stream_tags(&mut self) -> Option<Tags> {
        self.inner.take_stream_tags()
    }
}

/// `count` éléments de chaque canal à partir de `from`, copiés dans les tampons de la plage.
fn keep<'a, T: Copy>(planes: &[Vec<T>], kept: &'a mut Vec<Vec<T>>, from: usize, count: usize) -> &'a [Vec<T>] {
    kept.resize_with(planes.len(), Vec::new);
    for (plane, out) in planes.iter().zip(kept.iter_mut()) {
        out.clear();
        out.extend_from_slice(&plane[from..from + count]);
    }
    kept
}

#[cfg(test)]
#[path = "range_decoder_tests.rs"]
mod tests;
