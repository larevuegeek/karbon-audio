//! Lecture d'un fichier TTA natif : trames repérées par la table de l'en-tête, lues d'un
//! seul tenant. CRC-32 de trame faux : la trame est rendue telle que décodée, l'erreur est
//! signalée à l'appel suivant, puis le décodage peut reprendre ; trame illisible : muette.
//! Fichier tronqué : les trames complètes sont rendues, puis le flux s'arrête.

use super::tta_frame_decoder::TtaFrameDecoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioSpec, ReadSeek, invalid_data};
use crate::source::format::tta::{TtaHeader, read_tta_header};
use std::io::{self, Read, Seek, SeekFrom};

pub struct TtaDecoder {
    source: Box<dyn ReadSeek>,
    header: TtaHeader,
    frame: TtaFrameDecoder,
    data: Vec<u8>,
    next_frame: usize,
    /// Échantillons à retirer du prochain bloc (après un déplacement).
    skip: usize,
    pending: Option<io::Error>,
}

impl TtaDecoder {
    pub fn from_source(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let header = read_tta_header(&mut source)?;
        let frame = TtaFrameDecoder::new(&header.stream);
        Ok(Self { source, header, frame, data: Vec::new(), next_frame: 0, skip: 0, pending: None })
    }

    /// Durée de la trame `index`.
    fn frame_samples(&self, index: usize) -> usize {
        if index + 1 == self.header.frames.len() {
            self.header.stream.last_frame_length() as usize
        } else {
            self.header.stream.frame_length() as usize
        }
    }
}

impl AudioDecoder for TtaDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.header.stream.total_samples)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if let Some(error) = self.pending.take() {
            return Err(error);
        }
        loop {
            let Some(&entry) = self.header.frames.get(self.next_frame) else {
                return Ok(None);
            };
            let samples = self.frame_samples(self.next_frame);
            self.next_frame += 1;
            if entry.offset + u64::from(entry.size) > self.header.file_len {
                // Trame tronquée : fin du flux.
                self.next_frame = self.header.frames.len();
                return Ok(None);
            }
            self.data.resize(entry.size as usize, 0);
            self.source.seek(SeekFrom::Start(entry.offset))?;
            self.source.read_exact(&mut self.data)?;
            match self.frame.decode(&self.data, samples, None) {
                Ok(outcome) if outcome.crc_valid => {}
                Ok(_) => self.pending = Some(invalid_data("CRC de trame TTA incorrect")),
                Err(error) => {
                    self.frame.silence(samples);
                    self.pending = Some(error);
                }
            }
            let samples = self.frame.frames();
            if self.skip >= samples {
                self.skip -= samples;
                if let Some(error) = self.pending.take() {
                    return Err(error);
                }
                continue;
            }
            let skip = std::mem::take(&mut self.skip);
            self.frame.discard_front(skip);
            return Ok(Some(AudioBlock { spec: self.frame.spec(), frames: samples - skip, planes: self.frame.planes() }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.header.stream.total_samples);
        let length = u64::from(self.header.stream.frame_length());
        self.next_frame = (target / length) as usize;
        self.skip = (target % length) as usize;
        self.pending = None;
        Ok(target)
    }
}

