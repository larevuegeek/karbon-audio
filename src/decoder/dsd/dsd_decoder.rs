//! Lecture DSD brute (DSF, DFF) : les bits sont rendus tels quels, un plan par canal,
//! normalisés MSB-first. La conversion en PCM ou l'encapsulation DoP se font en aval.

use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, SampleFormat};
use crate::source::codec::dsd::{DsdInterleave, DsdLayout};
use std::io::{self, SeekFrom};

/// Octets par canal et par bloc rendu pour DFF (DSF suit ses blocs de 4096).
const DFF_BLOCK_BYTES: usize = 4096;

pub struct DsdDecoder {
    source: Box<dyn ReadSeek>,
    layout: DsdLayout,
    spec: AudioSpec,
    /// Octet de données (par canal) du prochain bloc.
    position: u64,
    /// Octets à ignorer au début du prochain bloc lu (après un déplacement dans un bloc DSF).
    skip: usize,
    bytes: Vec<u8>,
    planes: Vec<Vec<u8>>,
}

fn read_full(source: &mut dyn ReadSeek, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

impl DsdDecoder {
    pub(crate) fn new(mut source: Box<dyn ReadSeek>, layout: DsdLayout) -> io::Result<Self> {
        source.seek(SeekFrom::Start(layout.data_offset))?;
        let per_channel = match layout.interleave {
            DsdInterleave::Blocks { block_size, .. } => block_size as usize,
            DsdInterleave::Bytes => DFF_BLOCK_BYTES,
        };
        let channels = usize::from(layout.channels);
        Ok(Self {
            source,
            spec: AudioSpec {
                sample_rate: layout.sample_rate,
                channels: layout.channels,
                format: SampleFormat::Dsd,
            },
            layout,
            position: 0,
            skip: 0,
            bytes: vec![0; per_channel * channels],
            planes: vec![vec![0; per_channel]; channels],
        })
    }

    /// Octets significatifs par canal.
    fn total_bytes(&self) -> u64 {
        self.layout.total_bits.div_ceil(8)
    }
}

impl AudioDecoder for DsdDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.layout.total_bits)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let remaining = self.total_bytes().saturating_sub(self.position);
        if remaining == 0 {
            return Ok(None);
        }
        let channels = usize::from(self.layout.channels);
        let count = match self.layout.interleave {
            DsdInterleave::Blocks { block_size, lsb_first } => {
                let block = block_size as usize;
                let filled = read_full(&mut *self.source, &mut self.bytes[..block * channels])?;
                if filled < block * channels {
                    return Ok(None);
                }
                for (channel, plane) in self.planes.iter_mut().enumerate() {
                    let source = &self.bytes[channel * block..(channel + 1) * block];
                    if lsb_first {
                        for (target, &byte) in plane.iter_mut().zip(source) {
                            *target = byte.reverse_bits();
                        }
                    } else {
                        plane[..block].copy_from_slice(source);
                    }
                }
                // Après un déplacement au milieu d'un bloc : retirer le début.
                let skip = std::mem::take(&mut self.skip);
                if skip > 0 {
                    for plane in &mut self.planes {
                        plane.copy_within(skip..block, 0);
                    }
                }
                (block - skip).min(remaining as usize)
            }
            DsdInterleave::Bytes => {
                let wanted = DFF_BLOCK_BYTES.min(remaining as usize);
                let filled = read_full(&mut *self.source, &mut self.bytes[..wanted * channels])?;
                let frames = filled / channels;
                if frames == 0 {
                    return Ok(None);
                }
                for (channel, plane) in self.planes.iter_mut().enumerate() {
                    for (target, frame) in plane[..frames].iter_mut().zip(self.bytes.chunks_exact(channels)) {
                        *target = frame[channel];
                    }
                }
                frames
            }
        };
        self.position += count as u64;
        let bits = ((count as u64) * 8).min(self.layout.total_bits - (self.position - count as u64) * 8);
        Ok(Some(AudioBlock {
            spec: self.spec,
            frames: bits as usize,
            planes: AudioPlanes::Dsd(&self.planes),
        }))
    }

    /// Position au bit près arrondie à l'octet inférieur (8 échantillons, moins de 3 µs en DSD64).
    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.layout.total_bits) / 8;
        let channels = u64::from(self.layout.channels);
        let offset = match self.layout.interleave {
            DsdInterleave::Blocks { block_size, .. } => {
                let block = u64::from(block_size);
                self.skip = (target % block) as usize;
                (target / block) * block * channels
            }
            DsdInterleave::Bytes => target * channels,
        };
        self.source.seek(SeekFrom::Start(self.layout.data_offset + offset))?;
        // Prochain octet rendu : le début du bloc DSF est retiré par `next_block`.
        self.position = target;
        Ok(target * 8)
    }
}

#[cfg(test)]
#[path = "dsd_decoder_tests.rs"]
mod tests;
