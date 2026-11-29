//! Lecture d'un fichier WavPack (.wv) : trames de blocs `wvpk` lues à la suite, chacune
//! d'un seul tenant. Les blocs sans audio (métadonnées de WavPack 5) sont sautés ; des
//! octets étrangers entre deux blocs sont franchis en cherchant l'en-tête suivant ; un tag
//! de fin (APEv2, ID3v1) ou un bloc tronqué terminent le flux. La recherche s'appuie sur
//! un index des trames construit à la demande en sautant d'en-tête en en-tête. Un tag ID3v2
//! initial est sauté.

use super::wavpack_block::{BLOCK_HEADER_LEN, BlockHeader, StreamInfo, stream_info};
use crate::decoder::{ReadSeek, invalid_data};
use crate::tags::id3_detector::skip_id3_tag;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

/// Distance maximale parcourue pour retrouver un en-tête de bloc.
const RESYNC_LIMIT: u64 = 1 << 20;

/// Trame indexée : position de son premier bloc, premier échantillon et durée.
#[derive(Debug, Clone, Copy)]
struct IndexEntry {
    position: u64,
    first: u64,
    samples: u32,
}

/// Trame lue : blocs de `INITIAL_BLOCK` à `FINAL_BLOCK`, contenus dans `data`.
pub(crate) struct WavPackFrame<'a> {
    pub samples: u32,
    headers: &'a [(BlockHeader, Range<usize>)],
    data: &'a [u8],
}

impl<'a> WavPackFrame<'a> {
    /// En-tête et sous-blocs (après l'en-tête de 32 octets) de chaque bloc.
    pub(crate) fn blocks(&self) -> impl Iterator<Item = (BlockHeader, &'a [u8])> + '_ {
        self.headers.iter().map(|(header, range)| (*header, &self.data[range.clone()]))
    }
}

pub(crate) struct WavPackReader {
    source: Box<dyn ReadSeek>,
    file_len: u64,
    /// Position du prochain bloc à lire.
    position: u64,
    /// Position du premier bloc de la trame chargée.
    frame_start: u64,
    /// Position et indice du premier bloc audio : origine des positions du flux.
    start: u64,
    origin: u64,
    info: StreamInfo,
    data: Vec<u8>,
    headers: Vec<(BlockHeader, Range<usize>)>,
    index: Vec<IndexEntry>,
    /// Position où reprendre la construction de l'index (`None` : index complet).
    index_next: Option<u64>,
}

impl WavPackReader {
    pub(crate) fn open(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let file_len = source.seek(SeekFrom::End(0))?;
        let mut reader = Self {
            source,
            file_len,
            position: 0,
            frame_start: 0,
            start: 0,
            origin: 0,
            info: StreamInfo {
                sample_rate: 0,
                channels: 0,
                channel_mask: 0,
                format: super::StreamFormat::Float,
                total_samples: None,
            },
            data: Vec::new(),
            headers: Vec::new(),
            index: Vec::new(),
            index_next: None,
        };
        // Un tag ID3v2 initial (pochette comprise) est sauté d'un coup, sans recherche.
        reader.source.seek(SeekFrom::Start(0))?;
        let mut probe = Vec::with_capacity(16);
        (&mut reader.source).take(16).read_to_end(&mut probe)?;
        skip_id3_tag(&mut reader.source, &mut probe)?;
        let audio = reader.source.stream_position()? - probe.len() as u64;
        let start = reader.find_header(audio)?.ok_or_else(|| invalid_data("Aucun bloc WavPack"))?;
        reader.position = start;
        let mut first = None;
        while reader.load_frame()? {
            let (header, _) = &reader.headers[0];
            if header.block_samples > 0 {
                first = Some((reader.frame_start, header.block_index));
                break;
            }
        }
        let (start, origin) = first.ok_or_else(|| invalid_data("Aucun bloc audio WavPack"))?;
        let blocks: Vec<_> = reader.headers.iter().map(|(header, range)| (*header, &reader.data[range.clone()])).collect();
        reader.info = stream_info(&blocks, None).ok_or_else(|| invalid_data("Caractéristiques WavPack invalides"))?;
        reader.start = start;
        reader.origin = origin;
        reader.position = start;
        reader.index_next = Some(start);
        Ok(reader)
    }

    pub(crate) fn info(&self) -> StreamInfo {
        self.info
    }

    /// Prochaine trame audio, ou `None` à la fin du flux.
    pub(crate) fn next_frame(&mut self) -> io::Result<Option<WavPackFrame<'_>>> {
        loop {
            if !self.load_frame()? {
                return Ok(None);
            }
            let header = self.headers[0].0;
            if header.block_samples == 0 {
                continue;
            }
            return Ok(Some(WavPackFrame {
                samples: header.block_samples,
                headers: &self.headers,
                data: &self.data,
            }));
        }
    }

    /// Charge les blocs d'une trame à partir de `position` ; `false` à la fin du flux.
    fn load_frame(&mut self) -> io::Result<bool> {
        self.data.clear();
        self.headers.clear();
        let mut header_bytes = [0u8; BLOCK_HEADER_LEN];
        loop {
            let Some((position, header)) = self.header_at(self.position, &mut header_bytes)? else {
                // Plus d'en-tête : une trame incomplète est abandonnée.
                self.data.clear();
                self.headers.clear();
                return Ok(false);
            };
            self.position = position;
            if self.headers.is_empty() && !header.is_initial() {
                // Bloc orphelin (début de trame perdu) : sauté.
                self.position += u64::from(header.len);
                continue;
            }
            if let Some((first, _)) = self.headers.first()
                && (header.is_initial() || header.block_index != first.block_index)
            {
                // Trame interrompue : on repart de ce bloc.
                self.data.clear();
                self.headers.clear();
                continue;
            }
            if self.headers.is_empty() {
                self.frame_start = position;
            }
            let body = header.len as usize - BLOCK_HEADER_LEN;
            let offset = self.data.len();
            self.data.extend_from_slice(&header_bytes);
            self.data.resize(offset + BLOCK_HEADER_LEN + body, 0);
            self.source.seek(SeekFrom::Start(position + BLOCK_HEADER_LEN as u64))?;
            if read_full(self.source.as_mut(), &mut self.data[offset + BLOCK_HEADER_LEN..])? < body {
                // Bloc tronqué : fin du flux.
                self.position = self.file_len;
                self.data.clear();
                self.headers.clear();
                return Ok(false);
            }
            self.position += u64::from(header.len);
            self.headers.push((header, offset + BLOCK_HEADER_LEN..offset + header.len as usize));
            if header.is_final() {
                return Ok(true);
            }
        }
    }

    /// En-tête du bloc à `position` ou, après des octets étrangers, du suivant ; `None` à la
    /// fin du fichier ou devant un tag de fin.
    fn header_at(&mut self, position: u64, bytes: &mut [u8; BLOCK_HEADER_LEN]) -> io::Result<Option<(u64, BlockHeader)>> {
        bytes.fill(0);
        let complete = self.read_at(position, bytes)?;
        if let Some(header) = BlockHeader::parse(bytes.as_slice()) {
            return Ok(Some((position, header)));
        }
        if !complete || bytes.starts_with(b"APETAGEX") || bytes.starts_with(b"TAG") {
            return Ok(None);
        }
        let Some(found) = self.find_header(position + 1)? else {
            return Ok(None);
        };
        self.read_at(found, bytes)?;
        Ok(BlockHeader::parse(bytes.as_slice()).map(|header| (found, header)))
    }

    /// Lit `bytes.len()` octets à `position` ; `false` s'ils dépassent la fin du fichier.
    fn read_at(&mut self, position: u64, bytes: &mut [u8]) -> io::Result<bool> {
        if position + bytes.len() as u64 > self.file_len {
            return Ok(false);
        }
        self.source.seek(SeekFrom::Start(position))?;
        Ok(read_full(self.source.as_mut(), bytes)? == bytes.len())
    }

    /// Premier en-tête valide à partir de `from`, dans la limite de `RESYNC_LIMIT`.
    fn find_header(&mut self, from: u64) -> io::Result<Option<u64>> {
        let end = from.saturating_add(RESYNC_LIMIT).min(self.file_len);
        let mut chunk = vec![0u8; 64 * 1024];
        let mut position = from;
        while position + BLOCK_HEADER_LEN as u64 <= end {
            let len = (end - position).min(chunk.len() as u64) as usize;
            self.source.seek(SeekFrom::Start(position))?;
            let filled = read_full(self.source.as_mut(), &mut chunk[..len])?;
            if filled < BLOCK_HEADER_LEN {
                break;
            }
            let window = &chunk[..filled];
            let mut offset = 0;
            while let Some(found) = window[offset..].windows(4).position(|bytes| bytes == b"wvpk") {
                let at = offset + found;
                if at + BLOCK_HEADER_LEN > filled {
                    break;
                }
                if BlockHeader::parse(&window[at..]).is_some() {
                    return Ok(Some(position + at as u64));
                }
                offset = at + 1;
            }
            // Recouvrement : un en-tête à cheval sur deux fenêtres est retrouvé.
            position += (filled - BLOCK_HEADER_LEN + 1) as u64;
        }
        Ok(None)
    }

    /// Retour à la première trame audio.
    pub(crate) fn rewind(&mut self) {
        self.position = self.start;
    }

    /// Positionne la lecture sur la trame qui contient l'échantillon `target` (ou la
    /// dernière) ; renvoie le premier échantillon de cette trame.
    pub(crate) fn seek_to_sample(&mut self, target: u64) -> io::Result<u64> {
        self.extend_index(target)?;
        let found = self.index.partition_point(|entry| entry.first <= target);
        let Some(entry) = found.checked_sub(1).map(|index| self.index[index]) else {
            self.rewind();
            return Ok(0);
        };
        self.position = entry.position;
        Ok(entry.first)
    }

    /// Indexe les trames jusqu'à celle qui contient `target` (ou jusqu'à la fin).
    fn extend_index(&mut self, target: u64) -> io::Result<()> {
        if self.index.last().is_some_and(|last| last.first + u64::from(last.samples) > target) {
            return Ok(());
        }
        let Some(mut position) = self.index_next else { return Ok(()) };
        let mut bytes = [0u8; BLOCK_HEADER_LEN];
        loop {
            let Some((found, header)) = self.header_at(position, &mut bytes)? else {
                self.index_next = None;
                return Ok(());
            };
            if found + u64::from(header.len) > self.file_len {
                self.index_next = None;
                return Ok(());
            }
            position = found + u64::from(header.len);
            self.index_next = Some(position);
            if header.is_initial() && header.block_samples > 0 {
                let first = header.block_index.saturating_sub(self.origin);
                if self.index.last().is_none_or(|last| first > last.first) {
                    self.index.push(IndexEntry { position: found, first, samples: header.block_samples });
                }
                if first + u64::from(header.block_samples) > target {
                    return Ok(());
                }
            }
        }
    }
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
