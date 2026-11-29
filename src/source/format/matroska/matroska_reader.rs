//! Lecture d'un fichier Matroska / WebM : en-tête EBML, segment, puis les blocs de la piste
//! audio retenue, cluster après cluster.
//!
//! - Les éléments de premier niveau sont lus jusqu'au premier `Cluster` ; `SeekHead` permet
//!   de retrouver `Tracks` et `Cues` placés plus loin (fréquent pour `Cues`).
//! - Un bloc (`SimpleBlock`, ou `Block` d'un `BlockGroup`) porte un horodatage relatif au
//!   cluster et une ou plusieurs trames (laçage Xiph, EBML ou fixe).
//! - Les clusters de taille inconnue (flux en direct) se terminent au premier élément de
//!   premier niveau rencontré.
//! - La recherche s'appuie sur `Cues` ; à défaut, un index des clusters est construit en
//!   sautant d'un cluster à l'autre sans lire les blocs.

use super::ebml::{UNKNOWN_SIZE, children, float, int, read_header, read_signed_vint, read_vint, string, uint};
use super::matroska_track::{MatroskaTrack, read_audio_track};
use crate::decoder::{ReadSeek, invalid_data, unsupported};
use std::io::{self, BufReader, Read, Seek, SeekFrom};

mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const DOC_TYPE: u32 = 0x4282;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114D_9B74;
    pub const SEEK: u32 = 0x4DBB;
    pub const SEEK_ID: u32 = 0x53AB;
    pub const SEEK_POSITION: u32 = 0x53AC;
    pub const INFO: u32 = 0x1549_A966;
    pub const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
    pub const DURATION: u32 = 0x4489;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const CUES: u32 = 0x1C53_BB6B;
    pub const CUE_POINT: u32 = 0xBB;
    pub const CUE_TIME: u32 = 0xB3;
    pub const CUE_TRACK_POSITIONS: u32 = 0xB7;
    pub const CUE_TRACK: u32 = 0xF7;
    pub const CUE_CLUSTER_POSITION: u32 = 0xF1;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const TIMESTAMP: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const DISCARD_PADDING: u32 = 0x75A2;
    pub const TAGS: u32 = 0x1254_C367;
    pub const CHAPTERS: u32 = 0x1043_A770;
    pub const ATTACHMENTS: u32 = 0x1941_A469;
}

/// Éléments de premier niveau du segment : ils terminent un cluster de taille inconnue.
fn is_top_level(element: u32) -> bool {
    matches!(
        element,
        id::CLUSTER | id::SEEK_HEAD | id::INFO | id::TRACKS | id::CUES | id::TAGS | id::CHAPTERS | id::ATTACHMENTS | id::EBML
    )
}

const MAX_EBML_HEADER: u64 = 4 << 10;
const MAX_SMALL_ELEMENT: u64 = 16 << 20;
const MAX_CUES: u64 = 64 << 20;
const MAX_BLOCK: u64 = 64 << 20;
const MAX_TOP_LEVEL: usize = 4096;
const MAX_LACED_FRAMES: usize = 256;
const BUFFER: usize = 64 << 10;

/// Point d'entrée de recherche : horodatage (en unités du segment) et position du cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CuePoint {
    pub time: i64,
    pub position: u64,
}

/// Description du segment lue avant les clusters.
#[derive(Debug, Clone)]
pub(crate) struct MatroskaSegment {
    /// Nanosecondes par unité d'horodatage (1 000 000 par défaut : la milliseconde).
    pub timestamp_scale: u64,
    /// Durée annoncée, en unités d'horodatage.
    pub duration: Option<f64>,
    pub track: MatroskaTrack,
    pub cues: Vec<CuePoint>,
    pub first_cluster: u64,
    pub end: u64,
}

fn read_content(source: &mut impl Read, size: u64, limit: u64) -> io::Result<Vec<u8>> {
    if size == UNKNOWN_SIZE || size > limit {
        return Err(unsupported("Élément Matroska trop grand"));
    }
    let mut bytes = vec![0; size as usize];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_cues(bytes: &[u8], track: u64, segment_data: u64) -> Vec<CuePoint> {
    let mut cues = Vec::new();
    for (element, point) in children(bytes) {
        if element != id::CUE_POINT {
            continue;
        }
        let mut time = None;
        let mut position = None;
        for (element, value) in children(point) {
            match element {
                id::CUE_TIME => time = Some(uint(value) as i64),
                id::CUE_TRACK_POSITIONS => {
                    let mut cue_track = None;
                    let mut cluster = None;
                    for (element, value) in children(value) {
                        match element {
                            id::CUE_TRACK => cue_track = Some(uint(value)),
                            id::CUE_CLUSTER_POSITION => cluster = Some(uint(value)),
                            _ => {}
                        }
                    }
                    if cue_track.is_none_or(|cue_track| cue_track == track) {
                        position = position.or(cluster);
                    }
                }
                _ => {}
            }
        }
        if let (Some(time), Some(position)) = (time, position) {
            cues.push(CuePoint { time, position: segment_data.saturating_add(position) });
        }
    }
    cues.sort_by_key(|cue| cue.time);
    cues.dedup_by_key(|cue| cue.time);
    cues
}

/// En-tête EBML, segment et éléments de premier niveau jusqu'au premier cluster.
/// `with_cues` : charger l'index (inutile pour la seule sonde).
pub(crate) fn read_segment(source: &mut (impl Read + Seek), start: u64, with_cues: bool) -> io::Result<MatroskaSegment> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(start))?;
    let Some((id::EBML, size, _)) = read_header(source)? else {
        return Err(invalid_data("En-tête EBML absent"));
    };
    let header = read_content(source, size, MAX_EBML_HEADER)?;
    let doc_type = children(&header).find(|&(element, _)| element == id::DOC_TYPE).map(|(_, value)| string(value));
    if !matches!(doc_type.as_deref(), Some("matroska" | "webm")) {
        return Err(unsupported("Document EBML autre que Matroska ou WebM"));
    }
    let Some((id::SEGMENT, size, _)) = read_header(source)? else {
        return Err(invalid_data("Segment Matroska absent"));
    };
    // Les positions du SeekHead et des Cues sont relatives au début des données du segment.
    let segment_data = source.stream_position()?;
    let end = if size == UNKNOWN_SIZE { file_len } else { segment_data.saturating_add(size).min(file_len) };

    let (mut timestamp_scale, mut duration) = (1_000_000, None);
    let (mut tracks, mut cues_bytes, mut first_cluster) = (None, None, None);
    let (mut tracks_at, mut cues_at) = (None, None);
    let mut position = segment_data;
    for _ in 0..MAX_TOP_LEVEL {
        if position >= end {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        let Some((element, size, header_len)) = read_header(source)? else { break };
        if element == id::CLUSTER {
            first_cluster = Some(position);
            break;
        }
        if size == UNKNOWN_SIZE {
            break;
        }
        match element {
            id::SEEK_HEAD => {
                for (element, seek) in children(&read_content(source, size, MAX_SMALL_ELEMENT)?) {
                    if element != id::SEEK {
                        continue;
                    }
                    let (mut target, mut at) = (0, None);
                    for (element, value) in children(seek) {
                        match element {
                            id::SEEK_ID => target = uint(value) as u32,
                            id::SEEK_POSITION => at = Some(segment_data.saturating_add(uint(value))),
                            _ => {}
                        }
                    }
                    match target {
                        id::TRACKS => tracks_at = tracks_at.or(at),
                        id::CUES => cues_at = cues_at.or(at),
                        _ => {}
                    }
                }
            }
            id::INFO => {
                for (element, value) in children(&read_content(source, size, MAX_SMALL_ELEMENT)?) {
                    match element {
                        id::TIMESTAMP_SCALE => timestamp_scale = uint(value).max(1),
                        id::DURATION => duration = Some(float(value)).filter(|value| *value > 0.0),
                        _ => {}
                    }
                }
            }
            id::TRACKS if tracks.is_none() => tracks = Some(read_content(source, size, MAX_SMALL_ELEMENT)?),
            id::CUES if with_cues && cues_bytes.is_none() && size <= MAX_CUES => {
                cues_bytes = Some(read_content(source, size, MAX_CUES)?);
            }
            _ => {}
        }
        position = position.saturating_add(header_len).saturating_add(size);
    }
    // Éléments placés après les clusters, retrouvés par le SeekHead.
    let mut load_at = |at: Option<u64>, expected: u32, limit: u64| -> io::Result<Option<Vec<u8>>> {
        let Some(at) = at.filter(|&at| at < end) else { return Ok(None) };
        source.seek(SeekFrom::Start(at))?;
        match read_header(source)? {
            Some((element, size, _)) if element == expected && size <= limit => Ok(Some(read_content(source, size, limit)?)),
            _ => Ok(None),
        }
    };
    if tracks.is_none() {
        tracks = load_at(tracks_at, id::TRACKS, MAX_SMALL_ELEMENT)?;
    }
    let tracks = tracks.ok_or_else(|| invalid_data("Pistes Matroska absentes"))?;
    let track = read_audio_track(&tracks)?;
    if with_cues && cues_bytes.is_none() {
        cues_bytes = load_at(cues_at, id::CUES, MAX_CUES)?;
    }
    let cues = cues_bytes.map(|bytes| read_cues(&bytes, track.number, segment_data)).unwrap_or_default();
    Ok(MatroskaSegment {
        timestamp_scale,
        duration,
        track,
        cues,
        first_cluster: first_cluster.unwrap_or(end),
        end,
    })
}

/// Trame d'un bloc, empruntée au tampon du lecteur.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MatroskaPacket<'a> {
    /// Horodatage absolu du bloc (unités du segment), pour la première trame seulement.
    pub time: Option<i64>,
    pub data: &'a [u8],
    /// Remplissage à écarter en fin de bloc, en nanosecondes (dernière trame seulement).
    pub discard_padding: i64,
}

/// Lecture séquentielle des trames de la piste audio retenue.
pub(crate) struct MatroskaReader {
    source: BufReader<Box<dyn ReadSeek>>,
    segment: MatroskaSegment,
    /// Position de lecture dans le fichier.
    position: u64,
    /// Fin du cluster courant (`UNKNOWN_SIZE` : taille inconnue), `None` hors cluster.
    cluster_end: Option<u64>,
    cluster_time: i64,
    /// Contenu du dernier bloc et emplacement de ses trames.
    block: Vec<u8>,
    frames: Vec<(usize, usize)>,
    next_frame: usize,
    block_time: i64,
    block_discard: i64,
    /// Trame reconstituée (préfixe du retrait d'en-tête + trame).
    frame: Vec<u8>,
    /// Index des clusters construit en l'absence de `Cues`.
    cluster_index: Option<Vec<CuePoint>>,
}

impl MatroskaReader {
    pub(crate) fn open(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let segment = read_segment(&mut source, 0, true)?;
        let mut source = BufReader::with_capacity(BUFFER, source);
        source.seek(SeekFrom::Start(segment.first_cluster))?;
        let position = segment.first_cluster;
        Ok(Self {
            source,
            segment,
            position,
            cluster_end: None,
            cluster_time: 0,
            block: Vec::new(),
            frames: Vec::new(),
            next_frame: 0,
            block_time: 0,
            block_discard: 0,
            frame: Vec::new(),
            cluster_index: None,
        })
    }

    pub(crate) fn segment(&self) -> &MatroskaSegment {
        &self.segment
    }

    pub(crate) fn track(&self) -> &MatroskaTrack {
        &self.segment.track
    }

    fn jump(&mut self, position: u64) -> io::Result<()> {
        let distance = position as i128 - self.position as i128;
        if (0..=BUFFER as i128).contains(&distance) {
            self.source.seek_relative(distance as i64)?;
        } else {
            self.source.seek(SeekFrom::Start(position))?;
        }
        self.position = position;
        Ok(())
    }

    /// Revient au début d'un cluster (ou du premier), état de lecture remis à zéro.
    fn restart_at(&mut self, position: u64) -> io::Result<()> {
        self.source.seek(SeekFrom::Start(position))?;
        self.position = position;
        self.cluster_end = None;
        self.frames.clear();
        self.next_frame = 0;
        Ok(())
    }

    pub(crate) fn rewind(&mut self) -> io::Result<()> {
        self.restart_at(self.segment.first_cluster)
    }

    fn header(&mut self) -> io::Result<Option<(u32, u64, u64)>> {
        if self.position >= self.segment.end {
            return Ok(None);
        }
        let header = match read_header(&mut self.source) {
            Ok(header) => header,
            // Fichier coupé au milieu d'un en-tête : fin du flux.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => None,
            Err(error) => return Err(error),
        };
        if let Some((_, _, header_len)) = header {
            self.position += header_len;
        }
        Ok(header)
    }

    fn read_element(&mut self, size: u64, limit: u64) -> io::Result<Option<Vec<u8>>> {
        if size > limit {
            return Err(unsupported("Bloc Matroska trop grand"));
        }
        let mut bytes = vec![0; size as usize];
        match self.source.read_exact(&mut bytes) {
            Ok(()) => {
                self.position += size;
                Ok(Some(bytes))
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Trame suivante de la piste ; `None` à la fin du segment.
    pub(crate) fn next_packet(&mut self) -> io::Result<Option<MatroskaPacket<'_>>> {
        loop {
            if self.next_frame < self.frames.len() {
                return Ok(Some(self.take_frame()));
            }
            let Some((element, size, header_len)) = self.header()? else {
                return Ok(None);
            };
            if let Some(end) = self.cluster_end {
                let finished = if end == UNKNOWN_SIZE { is_top_level(element) } else { self.position - header_len >= end };
                if finished {
                    self.cluster_end = None;
                }
            }
            if self.cluster_end.is_none() {
                match element {
                    id::CLUSTER => {
                        self.cluster_end = Some(if size == UNKNOWN_SIZE { UNKNOWN_SIZE } else { self.position.saturating_add(size) });
                        self.cluster_time = 0;
                    }
                    // Un élément de premier niveau de taille inconnue (autre qu'un cluster)
                    // ne peut pas être sauté.
                    _ if size == UNKNOWN_SIZE => return Ok(None),
                    _ => self.jump(self.position.saturating_add(size))?,
                }
                continue;
            }
            if size == UNKNOWN_SIZE {
                return Err(invalid_data("Élément de cluster Matroska de taille inconnue"));
            }
            match element {
                id::TIMESTAMP => {
                    let Some(bytes) = self.read_element(size, 8)? else { return Ok(None) };
                    self.cluster_time = uint(&bytes) as i64;
                }
                id::SIMPLE_BLOCK => {
                    let Some(bytes) = self.read_element(size, MAX_BLOCK)? else { return Ok(None) };
                    self.load_block(bytes, 0)?;
                }
                id::BLOCK_GROUP => {
                    let Some(group) = self.read_element(size, MAX_BLOCK)? else { return Ok(None) };
                    let (mut block, mut discard) = (None, 0);
                    for (element, value) in children(&group) {
                        match element {
                            id::BLOCK => block = Some(value.to_vec()),
                            id::DISCARD_PADDING => discard = int(value),
                            _ => {}
                        }
                    }
                    if let Some(block) = block {
                        self.load_block(block, discard)?;
                    }
                }
                _ => self.jump(self.position.saturating_add(size))?,
            }
        }
    }

    fn take_frame(&mut self) -> MatroskaPacket<'_> {
        let index = self.next_frame;
        self.next_frame += 1;
        let (start, end) = self.frames[index];
        let last = self.next_frame == self.frames.len();
        let data = match &self.segment.track.header_strip {
            Some(prefix) => {
                self.frame.clear();
                self.frame.extend_from_slice(prefix);
                self.frame.extend_from_slice(&self.block[start..end]);
                &self.frame[..]
            }
            None => &self.block[start..end],
        };
        MatroskaPacket {
            time: (index == 0).then_some(self.block_time),
            data,
            discard_padding: if last { self.block_discard } else { 0 },
        }
    }

    /// En-tête du bloc (piste, horodatage relatif, drapeaux) puis ses trames.
    fn load_block(&mut self, block: Vec<u8>, discard: i64) -> io::Result<()> {
        let (track, track_len) = read_vint(&block).ok_or_else(|| invalid_data("Bloc Matroska tronqué"))?;
        if track != self.segment.track.number {
            return Ok(());
        }
        let header = block.get(track_len..track_len + 3).ok_or_else(|| invalid_data("Bloc Matroska tronqué"))?;
        let relative = i64::from(i16::from_be_bytes([header[0], header[1]]));
        let lacing = (header[2] >> 1) & 3;
        let start = track_len + 3;
        self.frames.clear();
        self.next_frame = 0;
        split_lacing(&block, start, lacing, &mut self.frames)?;
        self.block = block;
        self.block_time = self.cluster_time + relative;
        self.block_discard = discard;
        Ok(())
    }

    /// Place la lecture au cluster contenant l'instant `time` (unités du segment) ou juste
    /// avant ; l'appelant décode et écarte ce qui précède sa cible.
    pub(crate) fn seek_to_time(&mut self, time: i64) -> io::Result<()> {
        if self.segment.cues.is_empty() && self.cluster_index.is_none() {
            self.cluster_index = Some(self.build_cluster_index()?);
        }
        let points = if self.segment.cues.is_empty() {
            self.cluster_index.as_deref().unwrap_or(&[])
        } else {
            &self.segment.cues[..]
        };
        let index = points.partition_point(|point| point.time <= time);
        let position = match index.checked_sub(1) {
            Some(index) => points[index].position,
            None => self.segment.first_cluster,
        };
        self.restart_at(position)
    }

    /// Horodatage et position de chaque cluster de taille connue, sans lire leurs blocs.
    fn build_cluster_index(&mut self) -> io::Result<Vec<CuePoint>> {
        let mut index = Vec::new();
        let mut position = self.segment.first_cluster;
        self.restart_at(position)?;
        while position < self.segment.end {
            let Some((element, size, header_len)) = self.header()? else { break };
            if element != id::CLUSTER {
                if size == UNKNOWN_SIZE {
                    break;
                }
                position = self.position.saturating_add(size);
                self.jump(position)?;
                continue;
            }
            // Le premier enfant d'un cluster est en pratique son horodatage.
            let content = self.position;
            if let Some((id::TIMESTAMP, value_size, _)) = self.header()? {
                if let Some(bytes) = self.read_element(value_size, 8)? {
                    index.push(CuePoint { time: uint(&bytes) as i64, position: content - header_len });
                }
            }
            if size == UNKNOWN_SIZE {
                break;
            }
            position = content.saturating_add(size);
            self.jump(position)?;
        }
        Ok(index)
    }
}

/// Emplacement des trames d'un bloc à partir de `start` selon le laçage (0 : aucun,
/// 1 : Xiph, 2 : fixe, 3 : EBML).
fn split_lacing(block: &[u8], start: usize, lacing: u8, frames: &mut Vec<(usize, usize)>) -> io::Result<()> {
    let truncated = || invalid_data("Laçage Matroska tronqué");
    if lacing == 0 {
        frames.push((start, block.len()));
        return Ok(());
    }
    let count = usize::from(*block.get(start).ok_or_else(truncated)?) + 1;
    if count > MAX_LACED_FRAMES {
        return Err(truncated());
    }
    let mut position = start + 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        1 => {
            for _ in 1..count {
                let mut size = 0usize;
                loop {
                    let byte = *block.get(position).ok_or_else(truncated)?;
                    position += 1;
                    size += usize::from(byte);
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        3 => {
            let (first, len) = read_vint(&block[position..]).ok_or_else(truncated)?;
            position += len;
            let mut size = i64::try_from(first).map_err(|_| truncated())?;
            sizes.push(size as usize);
            for _ in 2..count {
                let (delta, len) = read_signed_vint(&block[position..]).ok_or_else(truncated)?;
                position += len;
                size += delta;
                if size < 0 {
                    return Err(truncated());
                }
                sizes.push(size as usize);
            }
        }
        _ => {
            // Laçage fixe : trames de même taille.
            let total = block.len().checked_sub(position).ok_or_else(truncated)?;
            if total % count != 0 {
                return Err(truncated());
            }
            sizes = vec![total / count; count - 1];
        }
    }
    for size in sizes {
        let end = position.checked_add(size).filter(|&end| end <= block.len()).ok_or_else(truncated)?;
        frames.push((position, end));
        position = end;
    }
    frames.push((position, block.len()));
    Ok(())
}

#[cfg(test)]
#[path = "matroska_reader_tests.rs"]
mod tests;
