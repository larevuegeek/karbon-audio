//! Lecture d'un fichier WavPack natif (.wv) : une trame de blocs par bloc rendu. Somme de
//! contrôle fausse : la trame est rendue telle que décodée (bloc illisible : muet), l'erreur
//! est signalée à l'appel suivant, puis le décodage peut reprendre. Les fichiers de
//! correction (.wvc) des fichiers hybrides ne sont pas lus : le décodage est celui du .wv
//! seul, avec perte.

use super::wavpack_frame_decoder::FrameDecoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioSpec, ReadSeek, SampleFormat, invalid_data};
use crate::source::format::wavpack::WavPackReader;
use std::io;

pub struct WavPackDecoder {
    reader: WavPackReader,
    frame: FrameDecoder,
    spec: AudioSpec,
    /// Unités de stockage (échantillons, octets en DSD) à retirer du prochain bloc.
    skip: u64,
    /// Erreur de la trame dont le bloc vient d'être rendu, signalée à l'appel suivant.
    pending: Option<io::Error>,
}

impl WavPackDecoder {
    pub fn from_source(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let reader = WavPackReader::open(source)?;
        let frame = FrameDecoder::new(&reader.info());
        Ok(Self { spec: frame.spec(), reader, frame, skip: 0, pending: None })
    }

    /// Échantillons rendus par unité de stockage : 8 bits par octet en DSD.
    fn unit(&self) -> u64 {
        if self.spec.format == SampleFormat::Dsd { 8 } else { 1 }
    }
}

impl AudioDecoder for WavPackDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.reader.info().total_samples.map(|samples| samples * self.unit())
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if let Some(error) = self.pending.take() {
            return Err(error);
        }
        let unit = self.unit() as usize;
        loop {
            let Some(frame) = self.reader.next_frame()? else {
                return Ok(None);
            };
            let samples = frame.samples as usize;
            let outcome = self.frame.decode(frame.blocks());
            if outcome.corrupt {
                self.pending = Some(invalid_data("Bloc WavPack corrompu"));
            }
            if self.skip >= samples as u64 {
                self.skip -= samples as u64;
                if let Some(error) = self.pending.take() {
                    return Err(error);
                }
                continue;
            }
            let skip = std::mem::take(&mut self.skip) as usize;
            if skip > 0 {
                self.frame.discard_front(skip, samples);
            }
            return Ok(Some(AudioBlock {
                spec: self.spec,
                frames: outcome.frames - skip * unit,
                planes: self.frame.planes(),
            }));
        }
    }

    /// En DSD, la position est arrondie à l'octet inférieur (8 échantillons).
    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let unit = self.unit();
        let mut target = frame / unit;
        if let Some(total) = self.reader.info().total_samples {
            target = target.min(total);
        }
        let first = self.reader.seek_to_sample(target)?;
        self.pending = None;
        self.skip = target - first;
        Ok(target * unit)
    }
}
