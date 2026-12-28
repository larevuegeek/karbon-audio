//! Lecture d'un fichier FLAC natif : tampon de lecture, trames successives et déplacement.
//! Une trame corrompue (CRC) est sautée après resynchronisation, comme le fait libFLAC.

use super::flac_crc::crc16;
use super::flac_frame::{FrameHeader, has_frame_sync};
use super::flac_frame_decoder::FlacFrameDecoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioSpec, ReadSeek};
use crate::source::codec::flac::FlacStreamInfo;
use crate::decoder::invalid_data;
use crate::decoder::stream_input::STREAM_READ;
use crate::source::format::flac::{FlacMetadata, FlacSeekPoint, find_raw_flac_frames, read_flac_metadata};
use super::flac_frame::parse_frame_header;
use std::io::Read as _;
use std::io::{self, SeekFrom};

/// Lecture séquentielle par tranches d'1 Mio : peu d'appels, adapté aux NAS et partages réseau.
const STREAM_CHUNK: usize = 1 << 20;
/// Lecture courte pendant la recherche d'une position.
const PROBE_CHUNK: usize = 64 << 10;
/// La dichotomie s'arrête sous cet écart ; le reste est décodé linéairement.
const BISECTION_STOP: u64 = 256 << 10;
/// Fin du fichier où chercher la dernière trame.
const LAST_FRAME_WINDOW: u64 = 256 << 10;

pub struct FlacDecoder {
    source: Box<dyn ReadSeek>,
    info: FlacStreamInfo,
    seek_points: Vec<FlacSeekPoint>,
    audio_offset: u64,
    file_len: u64,
    /// Tampon de lecture de taille fixe (agrandi seulement pour une trame géante).
    buffer: Vec<u8>,
    /// Début des octets non consommés dans `buffer`.
    start: usize,
    /// Fin des octets valides dans `buffer`.
    end: usize,
    /// Position dans le fichier de `buffer[0]`.
    buffer_offset: u64,
    end_of_file: bool,
    chunk: usize,
    /// Taille des lectures séquentielles (petite pour un flux).
    stream_chunk: usize,
    frame: FlacFrameDecoder,
    /// Premier échantillon du prochain bloc rendu.
    position: u64,
    /// Échantillons à retirer avant le prochain bloc rendu (après un déplacement).
    skip: u64,
}

impl FlacDecoder {
    pub fn from_source(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let mut metadata = read_flac_metadata(&mut source)?;
        if let Some(total) = missing_total(&mut source, &metadata)? {
            metadata.stream_info.total_samples = total;
        }
        Self::with_metadata(source, metadata)
    }

    /// Flux (radio, fichier en téléchargement), natif (`fLaC`) ou en trames brutes ; lu par
    /// petites tranches.
    pub(crate) fn from_stream(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let mut decoder = match read_flac_metadata(&mut source) {
            Ok(metadata) => Self::with_metadata(source, metadata)?,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Self::raw_frames(source, 16 * STREAM_READ)?,
            Err(error) => return Err(error),
        };
        decoder.stream_chunk = STREAM_READ;
        decoder.chunk = STREAM_READ;
        Ok(decoder)
    }

    fn with_metadata(source: Box<dyn ReadSeek>, metadata: FlacMetadata) -> io::Result<Self> {
        let FlacMetadata {
            stream_info,
            seek_points,
            audio_offset,
            file_len,
        } = metadata;
        let mut decoder = Self {
            frame: FlacFrameDecoder::new(&stream_info),
            source,
            info: stream_info,
            seek_points,
            audio_offset,
            file_len,
            buffer: vec![0; 2 * STREAM_CHUNK],
            start: 0,
            end: 0,
            buffer_offset: audio_offset,
            end_of_file: false,
            chunk: STREAM_CHUNK,
            stream_chunk: STREAM_CHUNK,
            position: 0,
            skip: 0,
        };
        decoder.reposition(audio_offset)?;
        Ok(decoder)
    }

    /// Flux de trames FLAC sans en-tête natif : paramètres tirés de la première trame valide
    /// (CRC-16 compris) trouvée dans le premier Mio.
    pub fn from_raw_frames(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        Self::raw_frames(source, STREAM_CHUNK)
    }

    /// Paramètres cherchés dans les `window` premiers octets.
    fn raw_frames(mut source: Box<dyn ReadSeek>, window: usize) -> io::Result<Self> {
        let file_len = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let mut head = Vec::new();
        std::io::Read::take(&mut source, window as u64).read_to_end(&mut head)?;
        let start = find_raw_flac_frames(&head).ok_or_else(|| invalid_data("Aucune trame FLAC"))?;
        let header = parse_frame_header(&head[start..])?;
        let (Some(sample_rate), Some(bits)) = (header.sample_rate, header.bits_per_sample) else {
            return Err(invalid_data("Trame FLAC sans paramètres explicites"));
        };
        let block = u16::try_from(header.block_size).unwrap_or(0);
        let mut info = FlacStreamInfo {
            min_block_size: block,
            max_block_size: block,
            min_frame_size: 0,
            max_frame_size: 0,
            sample_rate,
            channels: header.channels.channels() as u8,
            bits_per_sample: bits,
            total_samples: 0,
            md5: [0; 16],
        };
        // Vérifier la trame entière (CRC-16) avant de s'y fier.
        FlacFrameDecoder::new(&info).decode(&head[start..])?;
        if header.variable_block_size {
            info.min_block_size = 16.min(block);
        }
        Self::with_metadata(
            source,
            FlacMetadata {
                stream_info: info,
                seek_points: Vec::new(),
                audio_offset: start as u64,
                file_len,
            },
        )
    }

    #[cfg(all(test, feature = "transcode"))]
    pub fn stream_info(&self) -> &FlacStreamInfo {
        &self.info
    }

    fn reposition(&mut self, offset: u64) -> io::Result<()> {
        self.source.seek(SeekFrom::Start(offset))?;
        self.start = 0;
        self.end = 0;
        self.buffer_offset = offset;
        self.end_of_file = offset >= self.file_len;
        Ok(())
    }

    /// Ajoute une tranche au tampon ; renvoie `false` en fin de fichier.
    fn fill(&mut self) -> io::Result<bool> {
        if self.end_of_file {
            return Ok(false);
        }
        // Ramener les octets restants au début, sans remise à zéro du tampon.
        if self.start > 0 {
            self.buffer.copy_within(self.start..self.end, 0);
            self.buffer_offset += self.start as u64;
            self.end -= self.start;
            self.start = 0;
        }
        if self.buffer.len() - self.end < self.chunk {
            self.buffer.resize(self.end + self.chunk, 0);
        }
        let target = self.end + self.chunk;
        let mut total = 0;
        while self.end < target {
            match self.source.read(&mut self.buffer[self.end..target]) {
                Ok(0) => {
                    self.end_of_file = true;
                    break;
                }
                Ok(count) => {
                    self.end += count;
                    total += count;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(total > 0)
    }

    /// Décode la prochaine trame valide ; renvoie son en-tête et sa position dans le fichier.
    fn next_frame(&mut self) -> io::Result<Option<(FrameHeader, u64)>> {
        loop {
            if self.start >= self.end && !self.fill()? {
                return Ok(None);
            }
            match self.frame.decode(&self.buffer[self.start..self.end]) {
                Ok(decoded) => {
                    let offset = self.buffer_offset + self.start as u64;
                    self.start += decoded.length;
                    return Ok(Some((decoded.header, offset)));
                }
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    if !self.fill()? {
                        // Trame tronquée ou données parasites en fin de fichier (tag ID3v1…).
                        self.start = self.end;
                        return Ok(None);
                    }
                }
                Err(_) => self.resynchronize()?,
            }
        }
    }

    /// Avance jusqu'à la prochaine synchronisation de trame, au-delà de l'octet courant.
    fn resynchronize(&mut self) -> io::Result<()> {
        self.start += 1;
        loop {
            if let Some(found) = self.buffer[self.start.min(self.end)..self.end]
                .windows(2)
                .position(has_frame_sync)
            {
                self.start += found;
                return Ok(());
            }
            // Garder le dernier octet : il peut commencer une synchronisation.
            self.start = self.start.max(self.end.saturating_sub(1));
            if !self.fill()? {
                self.start = self.end;
                return Ok(());
            }
        }
    }

    /// Premier échantillon d'une trame d'après son en-tête.
    fn first_sample(&self, header: &FrameHeader) -> u64 {
        if header.variable_block_size {
            header.number
        } else {
            // Blocs fixes : numéro de trame × taille commune (celle de la trame si STREAMINFO
            // annonce 0, cas d'un bloc de 65 536).
            let block = match self.info.max_block_size {
                0 => u64::from(header.block_size),
                size => u64::from(size),
            };
            header.number * block
        }
    }

    /// Première trame valide à partir de `offset` : (premier échantillon, position).
    fn frame_after(&mut self, offset: u64) -> io::Result<Option<(u64, u64)>> {
        self.reposition(offset)?;
        if !self.fill()? {
            return Ok(None);
        }
        if !has_frame_sync(&self.buffer[..self.end]) {
            self.start = 0;
            self.resynchronize()?;
        }
        Ok(self
            .next_frame()?
            .map(|(header, offset)| (self.first_sample(&header), offset)))
    }

    fn locate(&mut self, target: u64) -> io::Result<(u64, u64)> {
        let mut low = (self.audio_offset, 0u64);
        if let Some(point) = self.seek_points.iter().rev().find(|point| point.sample <= target) {
            let offset = self.audio_offset.saturating_add(point.offset);
            if offset < self.file_len {
                low = (offset, point.sample);
            }
        }
        // Point de table suffisamment proche (moins d'une seconde) : pas de dichotomie.
        if target - low.1 <= u64::from(self.info.sample_rate) {
            return Ok(low);
        }
        // Longueur inconnue (fichier en téléchargement) : une dichotomie attendrait la fin du
        // fichier ; les trames sont parcourues depuis le point trouvé.
        let mut high = if self.file_len == u64::MAX { low.0 } else { self.file_len };
        while high > low.0 && high - low.0 > BISECTION_STOP {
            let middle = low.0 + (high - low.0) / 2;
            match self.frame_after(middle)? {
                Some((first, offset)) if offset < high && first <= target && offset > low.0 => {
                    low = (offset, first);
                }
                _ => high = middle,
            }
        }
        Ok(low)
    }
}

/// Longueur tue (encodage au fil de l'eau) ou impossible (données plus grosses que le même son sans
/// compression) : celle que donne la dernière trame. `None` : l'en-tête est juste, ou rien trouvé.
fn missing_total(source: &mut Box<dyn ReadSeek>, metadata: &FlacMetadata) -> io::Result<Option<u64>> {
    let info = &metadata.stream_info;
    let audio = metadata.file_len.saturating_sub(metadata.audio_offset);
    let raw = info.total_samples.saturating_mul(u64::from(info.channels) * u64::from(info.bits_per_sample.div_ceil(8)));
    if info.total_samples > 0 && audio <= raw.saturating_add(raw / 20 + PROBE_CHUNK as u64) {
        return Ok(None);
    }
    let from = metadata.file_len.saturating_sub(LAST_FRAME_WINDOW).max(metadata.audio_offset);
    source.seek(SeekFrom::Start(from))?;
    let mut tail = Vec::new();
    std::io::Read::take(&mut *source, LAST_FRAME_WINDOW).read_to_end(&mut tail)?;
    // Blocs fixes : 0 annonce une taille de 65 536.
    let block = if info.max_block_size == 0 { 1 << 16 } else { u64::from(info.max_block_size) };
    let mut frames: Vec<(usize, u64, u64)> = Vec::new();
    for at in 0..tail.len() {
        if !has_frame_sync(&tail[at..]) {
            continue;
        }
        let Ok(header) = parse_frame_header(&tail[at..]) else { continue };
        if header.sample_rate.is_some_and(|rate| rate != info.sample_rate) || header.channels.channels() != u16::from(info.channels) {
            continue;
        }
        let first = if header.variable_block_size { header.number } else { header.number * block };
        frames.push((at, first, first + u64::from(header.block_size)));
    }
    // Vraie trame : elle prolonge une précédente, ou son CRC-16 tombe juste en fin de fichier.
    let last = frames.iter().rev().find(|&&(at, first, _)| {
        frames.iter().any(|&(before, _, end)| before < at && end == first) || crc16(&tail[at..]) == 0
    });
    Ok(last.map(|&(_, _, end)| end).filter(|&end| end > info.total_samples))
}

impl AudioDecoder for FlacDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        (self.info.total_samples != 0).then_some(self.info.total_samples)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        loop {
            let Some((header, _)) = self.next_frame()? else {
                return Ok(None);
            };
            let frames = u64::from(header.block_size);
            if self.skip >= frames {
                self.skip -= frames;
                continue;
            }
            let skip = self.skip as usize;
            self.skip = 0;
            if skip > 0 {
                self.frame.discard_front(skip, frames as usize);
            }
            let count = frames as usize - skip;
            self.position += count as u64;
            return Ok(Some(self.frame.block(count)));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = match self.total_frames() {
            Some(total) => frame.min(total),
            None => frame,
        };
        self.chunk = PROBE_CHUNK.min(self.stream_chunk);
        let located = self.locate(target);
        self.chunk = self.stream_chunk;
        let (offset, first) = located?;
        self.reposition(offset)?;
        self.skip = target - first;
        self.position = target;
        Ok(target)
    }
}
