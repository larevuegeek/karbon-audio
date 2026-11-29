//! Lecture d'un DSDIFF compressé en DST : une trame `DSTF` (1/75 s) par bloc, rendue en DSD
//! brut MSB-first, bit pour bit identique au DSD d'origine. Les trames sont indépendantes :
//! un déplacement rejoint la trame visée (index `DSTI`, positions déjà vues, ou parcours des
//! en-têtes de chunks) puis retire les octets qui précèdent la position demandée.

use super::dst_frame_decoder::DstFrameDecoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, SampleFormat, invalid_data};
use crate::source::codec::dsd::DstLayout;
use std::io::{self, Read, SeekFrom};

/// Trames par seconde (588 échantillons à 44,1 kHz par multiple de 64·Fs).
const FRAMES_PER_SECOND: u32 = 75;
/// Fréquence maximale admise : DSD1024.
const MAX_SAMPLE_RATE: u32 = 1024 * 44_100;

pub struct DstDecoder {
    source: Box<dyn ReadSeek>,
    layout: DstLayout,
    spec: AudioSpec,
    frames: DstFrameDecoder,
    /// Échantillons (bits) par canal et par trame.
    frame_bits: u64,
    /// Taille maximale admise d'une trame compressée.
    max_frame: usize,
    frame: Vec<u8>,
    planes: Vec<Vec<u8>>,
    /// Position des chunks `DSTF` des premières trames, relevée au fil de la lecture.
    offsets: Vec<u64>,
    /// Numéro de la prochaine trame et position du prochain chunk à examiner.
    next_frame: u64,
    position: u64,
    /// Octets à retirer au début de la prochaine trame (après un déplacement).
    skip: usize,
}

impl DstDecoder {
    pub(crate) fn new(mut source: Box<dyn ReadSeek>, layout: DstLayout) -> io::Result<Self> {
        let rate = layout.sample_rate;
        if !rate.is_multiple_of(FRAMES_PER_SECOND * 8) || rate > MAX_SAMPLE_RATE {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Fréquence DST non prise en charge"));
        }
        let channels = usize::from(layout.channels);
        let frame_bytes = (rate / FRAMES_PER_SECOND / 8) as usize;
        let frames = DstFrameDecoder::new(channels, frame_bytes)?;
        // Trame en clair : un octet d'en-tête puis les données ; une trame codée plus longue
        // que deux fois cette taille est jugée corrompue.
        let plain = 1 + frame_bytes * channels;
        let known = layout.frame_count.unwrap_or(0).min(layout.frames_end.saturating_sub(layout.frames_start) / 12);
        source.seek(SeekFrom::Start(layout.frames_start))?;
        Ok(Self {
            source,
            spec: AudioSpec {
                sample_rate: rate,
                channels: layout.channels,
                format: SampleFormat::Dsd,
            },
            frames,
            frame_bits: u64::from(rate / FRAMES_PER_SECOND),
            max_frame: 2 * plain,
            frame: vec![0; plain + 64],
            planes: vec![vec![0; frame_bytes]; channels],
            offsets: Vec::with_capacity(known.min(1 << 20) as usize),
            next_frame: 0,
            position: layout.frames_start,
            skip: 0,
            layout,
        })
    }

    fn read_header(&mut self, position: u64) -> io::Result<([u8; 4], u64)> {
        self.source.seek(SeekFrom::Start(position))?;
        let mut bytes = [0u8; 12];
        self.source.read_exact(&mut bytes)?;
        Ok((
            bytes[..4].try_into().unwrap_or_default(),
            u64::from_be_bytes(bytes[4..].try_into().unwrap_or_default()),
        ))
    }

    /// Chunk `DSTF` à partir de `position` : sa position et la taille de ses données.
    fn find_frame(&mut self, mut position: u64) -> io::Result<Option<(u64, u64)>> {
        while position.saturating_add(12) <= self.layout.frames_end {
            let (id, size) = self.read_header(position)?;
            let content = position + 12;
            if size > self.layout.frames_end - content {
                // Trame tronquée en fin de fichier.
                return Ok(None);
            }
            if &id == b"DSTF" {
                return Ok(Some((position, size)));
            }
            position = content + size + (size & 1);
        }
        Ok(None)
    }

    /// Position du chunk de la trame `target` d'après l'index `DSTI` (début du chunk ou
    /// de ses données selon les écrivains), si elle désigne bien un `DSTF`.
    fn indexed_offset(&mut self, target: u64) -> io::Result<Option<u64>> {
        let Some((start, entries)) = self.layout.index else { return Ok(None) };
        if target >= entries {
            return Ok(None);
        }
        self.source.seek(SeekFrom::Start(start + target * 12))?;
        let mut entry = [0u8; 8];
        self.source.read_exact(&mut entry)?;
        let offset = u64::from_be_bytes(entry);
        for candidate in [Some(offset), offset.checked_sub(12)].into_iter().flatten() {
            if candidate < self.layout.frames_start || candidate.saturating_add(12) > self.layout.frames_end {
                continue;
            }
            if &self.read_header(candidate)?.0 == b"DSTF" {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    /// Place la lecture sur la trame `target`, ou à la fin du flux ; renvoie la trame atteinte.
    fn locate(&mut self, target: u64) -> io::Result<u64> {
        if let Some(&offset) = self.offsets.get(target as usize) {
            self.next_frame = target;
            self.position = offset;
            return Ok(target);
        }
        if let Some(offset) = self.indexed_offset(target)? {
            self.next_frame = target;
            self.position = offset;
            return Ok(target);
        }
        // Parcours des en-têtes depuis la dernière trame connue.
        let (mut frame, mut position) = match self.offsets.last() {
            Some(&offset) => (self.offsets.len() as u64 - 1, offset),
            None => (0, self.layout.frames_start),
        };
        while let Some((offset, size)) = self.find_frame(position)? {
            if frame as usize == self.offsets.len() {
                self.offsets.push(offset);
            }
            if frame == target {
                self.next_frame = target;
                self.position = offset;
                return Ok(target);
            }
            frame += 1;
            position = offset + 12 + size + (size & 1);
        }
        self.next_frame = frame;
        self.position = self.layout.frames_end;
        Ok(frame)
    }
}

impl AudioDecoder for DstDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.layout.frame_count.map(|count| count * self.frame_bits)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if self.layout.frame_count.is_some_and(|count| self.next_frame >= count) {
            return Ok(None);
        }
        let Some((offset, size)) = self.find_frame(self.position)? else {
            self.position = self.layout.frames_end;
            return Ok(None);
        };
        if size > self.max_frame as u64 {
            return Err(invalid_data("Trame DST trop grande"));
        }
        let size = size as usize;
        if self.frame.len() < size {
            self.frame.resize(size, 0);
        }
        self.source.read_exact(&mut self.frame[..size])?;
        if self.next_frame as usize == self.offsets.len() {
            self.offsets.push(offset);
        }
        self.position = offset + 12 + size as u64 + (size as u64 & 1);
        self.next_frame += 1;
        self.frames.decode(&self.frame[..size], &mut self.planes)?;

        let frame_bytes = (self.frame_bits / 8) as usize;
        let skip = std::mem::take(&mut self.skip).min(frame_bytes);
        if skip > 0 {
            for plane in &mut self.planes {
                plane.copy_within(skip..frame_bytes, 0);
            }
        }
        Ok(Some(AudioBlock {
            spec: self.spec,
            frames: (frame_bytes - skip) * 8,
            planes: AudioPlanes::Dsd(&self.planes),
        }))
    }

    /// Position arrondie à l'octet inférieur (8 échantillons), comme le DSD non compressé.
    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = self.total_frames().map_or(frame, |total| frame.min(total)) / 8 * 8;
        let wanted = target / self.frame_bits;
        if let Some(count) = self.layout.frame_count.filter(|&count| wanted >= count) {
            self.next_frame = count;
            self.skip = 0;
            return Ok(count * self.frame_bits);
        }
        let reached = self.locate(wanted)?;
        if reached < wanted {
            // Au-delà de la dernière trame présente : fin du flux.
            self.skip = 0;
            return Ok(reached * self.frame_bits);
        }
        self.skip = ((target - reached * self.frame_bits) / 8) as usize;
        Ok(target)
    }
}

#[cfg(test)]
#[path = "dst_decoder_tests.rs"]
mod tests;
