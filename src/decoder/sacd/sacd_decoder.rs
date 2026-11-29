//! Lecture d'une zone d'une image SACD : les secteurs audio sont lus par lots, leurs paquets
//! audio réassemblés en trames de 1/75 s (datées par le secteur où elles commencent), puis
//! chaque trame est décodée (DST) ou désentrelacée (DSD brut). Les trames étant
//! indépendantes, un déplacement cherche par dichotomie le secteur où commence la trame
//! visée. Trame illisible : silence DSD, l'erreur est signalée à l'appel suivant.
//! Une piste est une plage de trames de la zone : positions et durée y sont relatives.

use crate::decoder::dst::DstFrameDecoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, SampleFormat, invalid_data};
use crate::source::format::sacd::{DATA_TYPE_AUDIO, SECTOR_BYTES, SacdArea, SacdSector, read_sacd_disc};
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};

/// Secteurs lus d'un coup.
const BATCH: u64 = 64;
/// Silence DSD : motif de densité 1/2.
const DSD_SILENCE: u8 = 0x69;
/// Secteurs examinés au plus pour trouver un début de trame.
const FRAME_SEARCH: u64 = 32;

pub struct SacdDecoder {
    source: Box<dyn ReadSeek>,
    area: SacdArea,
    spec: AudioSpec,
    dst: Option<DstFrameDecoder>,
    frame_bytes: usize,
    planes: Vec<Vec<u8>>,
    batch: Vec<u8>,
    batch_first: u64,
    batch_sectors: u64,
    next_sector: u64,
    /// Trame en cours d'assemblage (instant, données).
    current: Option<(u64, Vec<u8>)>,
    complete: VecDeque<(u64, Vec<u8>)>,
    /// Plage lue (zone entière ou piste) : première trame et nombre de trames.
    first_frame: u64,
    frames: u64,
    /// Prochaine trame à rendre et fin (exclue) de la plage lue.
    next_frame: u64,
    end_frame: u64,
    /// Octets à retirer du prochain bloc (après un déplacement).
    skip: usize,
    pending: Option<io::Error>,
}

impl SacdDecoder {
    /// Zone par défaut du disque : la stéréo, à défaut la multicanal.
    pub fn from_source(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let disc = read_sacd_disc(&mut source)?;
        let area = disc.default_area().cloned().ok_or_else(|| invalid_data("SACD sans zone audio"))?;
        Self::with_area(source, area)
    }

    pub(crate) fn with_area(source: Box<dyn ReadSeek>, area: SacdArea) -> io::Result<Self> {
        let frames = area.frames;
        Self::with_range(source, area, 0, frames)
    }

    /// `frames` trames de 1/75 s de la zone à partir de la trame `first_frame` (une piste).
    pub(crate) fn with_range(source: Box<dyn ReadSeek>, area: SacdArea, first_frame: u64, frames: u64) -> io::Result<Self> {
        let first_frame = first_frame.min(area.frames);
        let frames = frames.min(area.frames - first_frame);
        let channels = usize::from(area.channels);
        let frame_bytes = area.frame_bytes();
        let dst = if area.dst { Some(DstFrameDecoder::new(channels, frame_bytes)?) } else { None };
        let mut decoder = Self {
            source,
            spec: AudioSpec { sample_rate: area.sample_rate, channels: area.channels, format: SampleFormat::Dsd },
            dst,
            frame_bytes,
            planes: vec![vec![0; frame_bytes]; channels],
            batch: Vec::new(),
            batch_first: 0,
            batch_sectors: 0,
            next_sector: area.first_sector,
            current: None,
            complete: VecDeque::new(),
            first_frame,
            frames,
            next_frame: first_frame,
            end_frame: first_frame + frames,
            skip: 0,
            pending: None,
            area,
        };
        if first_frame > 0 {
            decoder.seek(0)?;
        }
        Ok(decoder)
    }

    /// Bits par canal et par trame.
    fn frame_bits(&self) -> u64 {
        self.frame_bytes as u64 * 8
    }

    /// Octets du secteur `sector`, lu par lots ; `None` au-delà des données.
    fn sector(&mut self, sector: u64) -> io::Result<Option<&[u8]>> {
        if sector < self.batch_first || sector >= self.batch_first + self.batch_sectors {
            let count = BATCH.min(self.area.last_sector + 1 - sector);
            self.batch.resize((count * SECTOR_BYTES) as usize, 0);
            self.source.seek(SeekFrom::Start(sector * SECTOR_BYTES))?;
            let mut filled = 0;
            while filled < self.batch.len() {
                match self.source.read(&mut self.batch[filled..]) {
                    Ok(0) => break,
                    Ok(read) => filled += read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            self.batch_first = sector;
            self.batch_sectors = filled as u64 / SECTOR_BYTES;
            if self.batch_sectors == 0 {
                return Ok(None);
            }
        }
        let start = ((sector - self.batch_first) * SECTOR_BYTES) as usize;
        Ok(Some(&self.batch[start..start + SECTOR_BYTES as usize]))
    }

    /// Lit le secteur suivant et range ses trames ; `false` à la fin de la zone.
    fn read_next_sector(&mut self) -> io::Result<bool> {
        if self.next_sector > self.area.last_sector {
            return Ok(false);
        }
        let index = self.next_sector;
        self.next_sector += 1;
        let Some(bytes) = self.sector(index)? else { return Ok(false) };
        let sector = SacdSector::parse(bytes)?;
        let bytes = &self.batch[((index - self.batch_first) * SECTOR_BYTES) as usize..][..SECTOR_BYTES as usize];
        let mut times = sector.frame_times().iter();
        for packet in sector.packets() {
            if packet.data_type != DATA_TYPE_AUDIO {
                continue;
            }
            if packet.frame_start {
                let time = *times.next().ok_or_else(|| invalid_data("Trame SACD non datée"))?;
                if let Some(frame) = self.current.take() {
                    self.complete.push_back(frame);
                }
                self.current = Some((time, Vec::with_capacity(self.frame_bytes * usize::from(self.area.channels))));
            }
            // Avant le premier début de trame (après un déplacement) : fin d'une trame ignorée.
            if let Some((_, data)) = &mut self.current {
                data.extend_from_slice(&bytes[packet.offset..packet.offset + packet.len]);
            }
        }
        Ok(true)
    }

    /// Prochaine trame complète.
    fn next_complete(&mut self) -> io::Result<Option<(u64, Vec<u8>)>> {
        loop {
            if let Some(frame) = self.complete.pop_front() {
                return Ok(Some(frame));
            }
            match self.read_next_sector() {
                Ok(true) => {}
                Ok(false) => return Ok(self.current.take()),
                // Secteur illisible : la trame en cours est perdue.
                Err(error) => {
                    self.current = None;
                    self.pending.get_or_insert(error);
                }
            }
        }
    }

    fn decode(&mut self, data: &[u8]) -> io::Result<()> {
        let channels = usize::from(self.area.channels);
        match &mut self.dst {
            Some(decoder) => decoder.decode(data, &mut self.planes),
            None => {
                let data = data.get(..self.frame_bytes * channels).ok_or_else(|| invalid_data("Trame DSD SACD incomplète"))?;
                for (channel, plane) in self.planes.iter_mut().enumerate() {
                    for (target, frame) in plane.iter_mut().zip(data.chunks_exact(channels)) {
                        *target = frame[channel];
                    }
                }
                Ok(())
            }
        }
    }

    /// Instant de la première trame qui commence dans le secteur `sector` ou peu après.
    fn first_time(&mut self, sector: u64) -> io::Result<Option<u64>> {
        for index in sector..(sector + FRAME_SEARCH).min(self.area.last_sector + 1) {
            let Some(bytes) = self.sector(index)? else { return Ok(None) };
            let parsed = SacdSector::parse(bytes)?;
            if let Some(&time) = parsed.frame_times().first() {
                return Ok(Some(time));
            }
        }
        Ok(None)
    }
}

impl AudioDecoder for SacdDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.frames * self.frame_bits())
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if let Some(error) = self.pending.take() {
            return Err(error);
        }
        loop {
            if self.next_frame >= self.end_frame {
                return Ok(None);
            }
            let Some((time, data)) = self.next_complete()? else {
                return Ok(None);
            };
            if time < self.next_frame {
                continue;
            }
            self.next_frame = time + 1;
            if let Err(error) = self.decode(&data) {
                for plane in &mut self.planes {
                    plane.fill(DSD_SILENCE);
                }
                self.pending = Some(error);
            }
            let skip = std::mem::take(&mut self.skip);
            if skip > 0 {
                for plane in &mut self.planes {
                    plane.copy_within(skip.., 0);
                }
            }
            return Ok(Some(AudioBlock {
                spec: self.spec,
                frames: (self.frame_bytes - skip) * 8,
                planes: AudioPlanes::Dsd(&self.planes),
            }));
        }
    }

    /// Position arrondie à l'octet inférieur (8 échantillons).
    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let total = self.frames * self.frame_bits();
        let target = frame.min(total) / 8 * 8;
        let absolute = self.first_frame * self.frame_bits() + target;
        let target_frame = absolute / self.frame_bits();
        // Dernier secteur dont la première trame commence au plus tard à la trame visée.
        let (mut low, mut high) = (self.area.first_sector, self.area.last_sector);
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            match self.first_time(middle)? {
                Some(time) if time <= target_frame => low = middle,
                _ => high = middle - 1,
            }
        }
        self.next_sector = low;
        self.current = None;
        self.complete.clear();
        self.next_frame = target_frame;
        self.skip = ((absolute % self.frame_bits()) / 8) as usize;
        self.pending = None;
        Ok(target)
    }
}
