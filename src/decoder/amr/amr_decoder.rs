//! Lecture d'un fichier AMR (bande étroite ou large) au format de stockage : trames
//! parcourues une fois à l'ouverture
//! (durée, position d'une trame sur 50), décodées par lots. Déplacement : le décodage
//! reprend 100 trames (2 s) avant la cible, sans rien rendre, pour que les prédicteurs et
//! les historiques du décodeur convergent.

use super::amr_nb_decoder::{amr_nb_frame_bytes, AmrNbDecoder};
use super::amr_wb_decoder::{amr_wb_frame_bytes, AmrWbDecoder};
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, PacketDecoder, ReadSeek, SampleFormat, invalid_data};
use crate::source::format::amr::{AMR_NB_MAGIC, AMR_WB_MAGIC};
use std::io::{self, BufReader, Read, Seek, SeekFrom};

/// Positions retenues : une trame sur `INDEX_STEP`.
const INDEX_STEP: u64 = 50;
const PRE_ROLL: u64 = 100;
/// Trames rendues par bloc.
const BATCH: usize = 25;
/// Échantillons d'une trame large bande (le plus grand des deux).
const MAX_FRAME: usize = 320;

enum Core {
    Narrow(Box<AmrNbDecoder>),
    Wide(Box<AmrWbDecoder>),
}

impl Core {
    fn new(wide: bool) -> Self {
        if wide { Self::Wide(Box::default()) } else { Self::Narrow(Box::default()) }
    }
}

pub struct AmrDecoder {
    source: BufReader<Box<dyn ReadSeek>>,
    decoder: Core,
    wide: bool,
    /// Échantillons par trame.
    frame_len: usize,
    data_start: u64,
    spec: AudioSpec,
    frames: u64,
    index: Vec<u64>,
    next_frame: u64,
    skip: usize,
    pcm: [i16; MAX_FRAME],
    data: [u8; 64],
    planes: Vec<Vec<i32>>,
}

impl AmrDecoder {
    pub fn from_source(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let mut source = BufReader::with_capacity(64 << 10, source);
        source.seek(SeekFrom::Start(0))?;
        let mut magic = [0u8; 9];
        source.read_exact(&mut magic[..6])?;
        let wide = if &magic[..6] == AMR_NB_MAGIC {
            false
        } else {
            source.read_exact(&mut magic[6..])?;
            if magic != AMR_WB_MAGIC {
                return Err(invalid_data("Signature AMR absente"));
            }
            true
        };
        let data_start = if wide { AMR_WB_MAGIC.len() } else { AMR_NB_MAGIC.len() } as u64;
        // Parcours des trames : nombre et positions.
        let mut index = Vec::new();
        let mut frames = 0u64;
        let mut offset = data_start;
        let mut header = [0u8; 1];
        let mut data = [0u8; 64];
        loop {
            match source.read(&mut header) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            let size = frame_bytes(wide, header[0]);
            if size > 0 && read_full(&mut source, &mut data[..size])? < size {
                // Dernière trame tronquée : ignorée.
                break;
            }
            if frames.is_multiple_of(INDEX_STEP) {
                index.push(offset);
            }
            frames += 1;
            offset += 1 + size as u64;
        }
        let frame_len = if wide { 320 } else { 160 };
        let mut decoder = Self {
            source,
            decoder: Core::new(wide),
            wide,
            frame_len,
            data_start,
            spec: AudioSpec { sample_rate: if wide { 16_000 } else { 8000 }, channels: 1, format: SampleFormat::Int { bits: 16 } },
            frames,
            index,
            next_frame: 0,
            skip: 0,
            pcm: [0; MAX_FRAME],
            data: [0; 64],
            planes: vec![Vec::with_capacity(BATCH * frame_len)],
        };
        decoder.restart(0)?;
        Ok(decoder)
    }

    /// Décodeur neuf positionné sur la trame `frame` (multiple de `INDEX_STEP`).
    fn restart(&mut self, frame: u64) -> io::Result<()> {
        let offset = self.index.get((frame / INDEX_STEP) as usize).copied().unwrap_or(self.data_start);
        self.source.seek(SeekFrom::Start(offset))?;
        self.decoder = Core::new(self.wide);
        self.next_frame = frame;
        Ok(())
    }

    /// Décode la trame suivante dans `pcm`.
    fn decode_next(&mut self) -> io::Result<()> {
        let mut header = [0u8; 1];
        self.source.read_exact(&mut header)?;
        let size = frame_bytes(self.wide, header[0]);
        self.source.read_exact(&mut self.data[..size])?;
        match &mut self.decoder {
            Core::Narrow(decoder) => decoder.decode_frame(header[0], &self.data[..size], (&mut self.pcm[..160]).try_into().unwrap()),
            Core::Wide(decoder) => decoder.decode_frame(header[0], &self.data[..size], &mut self.pcm),
        }
        self.next_frame += 1;
        Ok(())
    }
}

/// Octets de données d'une trame d'après son octet d'en-tête.
fn frame_bytes(wide: bool, header: u8) -> usize {
    let frame_type = (header >> 3) & 0x0F;
    if wide { amr_wb_frame_bytes(frame_type) } else { amr_nb_frame_bytes(frame_type) }
}

fn read_full(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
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

impl AudioDecoder for AmrDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.frames * self.frame_len as u64)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let mut plane = std::mem::take(&mut self.planes[0]);
        plane.clear();
        while plane.len() < BATCH * self.frame_len && self.next_frame < self.frames {
            self.decode_next()?;
            let skip = std::mem::take(&mut self.skip);
            plane.extend(self.pcm[skip..self.frame_len].iter().map(|&sample| i32::from(sample)));
        }
        let frames = plane.len();
        self.planes[0] = plane;
        if frames == 0 {
            return Ok(None);
        }
        Ok(Some(AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Int(&self.planes) }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let frame_len = self.frame_len as u64;
        let total = self.frames * frame_len;
        let target = frame.min(total);
        let target_frame = target / frame_len;
        let start = target_frame.saturating_sub(PRE_ROLL) / INDEX_STEP * INDEX_STEP;
        self.restart(start)?;
        while self.next_frame < target_frame {
            self.decode_next()?;
        }
        self.skip = (target % frame_len) as usize;
        Ok(target)
    }
}

/// Paquets d'une piste MPEG-4 / 3GP (`samr`, `sawb`) : une ou plusieurs trames au format de
/// stockage, chacune précédée de son octet d'en-tête.
pub(crate) struct AmrPacketDecoder {
    decoder: Core,
    wide: bool,
    spec: AudioSpec,
    pcm: [i16; MAX_FRAME],
    planes: Vec<Vec<i32>>,
}

impl AmrPacketDecoder {
    pub(crate) fn new(wide: bool) -> Self {
        Self {
            decoder: Core::new(wide),
            wide,
            spec: AudioSpec { sample_rate: if wide { 16_000 } else { 8000 }, channels: 1, format: SampleFormat::Int { bits: 16 } },
            pcm: [0; MAX_FRAME],
            planes: vec![Vec::new()],
        }
    }
}

impl PacketDecoder for AmrPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frame_len = if self.wide { 320 } else { 160 };
        let plane = &mut self.planes[0];
        plane.clear();
        let mut rest = packet;
        while let Some((&header, data)) = rest.split_first() {
            let size = frame_bytes(self.wide, header);
            if data.len() < size {
                break;
            }
            match &mut self.decoder {
                Core::Narrow(decoder) => decoder.decode_frame(header, &data[..size], (&mut self.pcm[..160]).try_into().unwrap()),
                Core::Wide(decoder) => decoder.decode_frame(header, &data[..size], &mut self.pcm),
            }
            plane.extend(self.pcm[..frame_len].iter().map(|&sample| i32::from(sample)));
            rest = &data[size..];
        }
        Ok(AudioBlock { spec: self.spec, frames: self.planes[0].len(), planes: AudioPlanes::Int(&self.planes) })
    }

    fn reset(&mut self) {
        self.decoder = Core::new(self.wide);
    }
}
