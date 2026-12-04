//! AAC sans conteneur, décodé par `AacDecoder`.
//! ADTS : les trames sont indexées à l'ouverture (durée et position exactes, déplacement
//! direct sur la trame). ADIF : un en-tête puis des blocs bruts enchaînés, lus à la suite.
//! Flux ADTS (radio, fichier en téléchargement) : trames lues à la suite, sans index ni
//! durée ; la première est confirmée par la suivante, ce qui permet de prendre le flux en
//! cours de route.

use super::{AacDecoder, AudioSpecificConfig, ProgramConfig};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::stream_input::STREAM_READ;
use crate::decoder::{AudioBlock, AudioDecoder, AudioSpec, PacketDecoder, ReadSeek, invalid_data, unsupported};
use crate::source::format::raw_aac::{AAC_SAMPLE_RATES, has_adts_sync, parse_adts_header};
use std::io::{self, Read, SeekFrom};

const WINDOW: usize = 1 << 20;
/// Taille maximale d'un bloc brut : 6144 bits par canal, 48 canaux au plus.
const MAX_RAW_BLOCK: usize = 768 * 48;

/// Lecture fenêtrée : peu d'appels au système, adaptée aux partages réseau.
struct Window {
    source: Box<dyn ReadSeek>,
    buffer: Vec<u8>,
    offset: u64,
    length: usize,
    /// Flux : on n'attend que les octets demandés, pas une fenêtre pleine.
    stream: bool,
}

impl Window {
    fn new(source: Box<dyn ReadSeek>) -> Self {
        Self {
            source,
            buffer: vec![0; WINDOW],
            offset: 0,
            length: 0,
            stream: false,
        }
    }

    fn new_stream(source: Box<dyn ReadSeek>) -> Self {
        Self { buffer: vec![0; 2 * STREAM_READ], stream: true, ..Self::new(source) }
    }

    /// Taille d'une recherche de synchronisation.
    fn search_len(&self) -> usize {
        if self.stream { STREAM_READ } else { 64 * 1024 }
    }

    /// Octets à partir de `position`, au plus `wanted` (moins en fin de fichier).
    fn get(&mut self, position: u64, wanted: usize) -> io::Result<&[u8]> {
        let inside = position >= self.offset && position + wanted as u64 <= self.offset + self.length as u64;
        if !inside {
            if self.buffer.len() < wanted {
                self.buffer.resize(wanted, 0);
            }
            self.source.seek(SeekFrom::Start(position))?;
            let mut filled = 0;
            let target = if self.stream { wanted } else { self.buffer.len() };
            while filled < target {
                match self.source.read(&mut self.buffer[filled..]) {
                    Ok(0) => break,
                    Ok(count) => filled += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            self.offset = position;
            self.length = filled;
        }
        let start = (position - self.offset) as usize;
        let end = (start + wanted).min(self.length);
        Ok(&self.buffer[start.min(end)..end])
    }
}

enum Layout {
    /// (position, longueur totale, longueur d'en-tête) de chaque trame.
    Adts(Vec<(u64, u32, u8)>),
    /// Flux : trames lues à la suite à partir de `next` ; `first` : première trame.
    AdtsStream { first: u64 },
    Adif { data_start: u64 },
}

pub struct RawAacDecoder {
    window: Window,
    decoder: AacDecoder,
    layout: Layout,
    /// Prochaine trame ADTS, ou prochaine position ADIF.
    next: u64,
    /// Échantillons à retirer avant le prochain bloc rendu (après un déplacement).
    skip: u64,
    /// Trames décodées sans être rendues (amorce du recouvrement après un déplacement).
    silent: u64,
    frame_length: u64,
}

impl RawAacDecoder {
    pub fn from_source(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let mut window = Window::new(source);
        let head = window.get(0, 16)?.to_vec();
        // Tags ID3v2 éventuels devant un flux ADTS.
        let start = crate::tags::id3_detector::initial_id3_len(&head).unwrap_or(0);
        let head = window.get(start, 4096)?.to_vec();
        if head.starts_with(b"ADIF") {
            let (config, data_start) = parse_adif_header(&head)?;
            let decoder = AacDecoder::from_config(config)?;
            return Ok(Self {
                window,
                frame_length: decoder.frame_length() as u64,
                decoder,
                layout: Layout::Adif { data_start: start + data_start },
                next: start + data_start,
                skip: 0,
                silent: 0,
            });
        }
        let frames = index_adts(&mut window, start)?;
        let (first_offset, _, _) = *frames.first().ok_or_else(|| invalid_data("Aucune trame ADTS"))?;
        let first = parse_adts_header(window.get(first_offset, 7)?).ok_or_else(|| invalid_data("En-tête ADTS invalide"))?;
        if first.channel_configuration == 0 {
            return Err(unsupported("ADTS avec PCE dans le flux non pris en charge"));
        }
        let mut decoder = AacDecoder::new(&first.audio_specific_config())?;
        // SBR implicite : signalé seulement par les éléments FIL de la première trame décodable.
        for &(offset, length, header) in frames.iter().take(8) {
            let payload = window.get(offset, length as usize)?;
            let payload = payload.get(usize::from(header)..).unwrap_or_default();
            if decoder.detect_implicit_sbr(payload).is_ok() {
                break;
            }
        }
        Ok(Self {
            window,
            frame_length: decoder.frame_length() as u64,
            decoder,
            layout: Layout::Adts(frames),
            next: 0,
            skip: 0,
            silent: 0,
        })
    }
}

impl RawAacDecoder {
    /// Flux ADTS (radio, fichier en téléchargement), pris au besoin en cours de route.
    pub(crate) fn from_stream(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let mut window = Window::new_stream(source);
        let head = window.get(0, 16)?.to_vec();
        let start = crate::tags::id3_detector::initial_id3_len(&head).unwrap_or(0);
        let first = first_adts_frame(&mut window, start)?;
        let header = parse_adts_header(window.get(first, 9)?).ok_or_else(|| invalid_data("En-tête ADTS invalide"))?;
        if header.channel_configuration == 0 {
            return Err(unsupported("ADTS avec PCE dans le flux non pris en charge"));
        }
        let mut decoder = AacDecoder::new(&header.audio_specific_config())?;
        // SBR implicite : signalé par les éléments FIL de la première trame décodable.
        let mut position = first;
        for _ in 0..8 {
            let Some(at) = next_adts_frame(&mut window, position)? else { break };
            let Some(frame) = parse_adts_header(window.get(at, 9)?) else { break };
            let payload = window.get(at, frame.frame_length)?;
            let payload = payload.get(frame.header_length..).unwrap_or_default();
            if decoder.detect_implicit_sbr(payload).is_ok() {
                break;
            }
            position = at + frame.frame_length as u64;
        }
        Ok(Self {
            window,
            frame_length: decoder.frame_length() as u64,
            decoder,
            layout: Layout::AdtsStream { first },
            next: first,
            skip: 0,
            silent: 0,
        })
    }
}

/// Première trame ADTS à partir de `from`, confirmée par une trame de même format juste
/// après (une synchronisation isolée peut être un hasard des données).
fn first_adts_frame(window: &mut Window, from: u64) -> io::Result<u64> {
    let mut position = from;
    loop {
        let Some(at) = next_adts_frame(window, position)? else {
            return Err(invalid_data("Aucune trame ADTS"));
        };
        let header = parse_adts_header(window.get(at, 9)?).ok_or_else(|| invalid_data("En-tête ADTS invalide"))?;
        let following = window.get(at + header.frame_length as u64, 9)?.to_vec();
        if following.len() < 7 {
            // Fin du flux juste après : la trame seule fait foi.
            return Ok(at);
        }
        if parse_adts_header(&following).is_some_and(|next| {
            next.sampling_index == header.sampling_index && next.channel_configuration == header.channel_configuration
        }) {
            return Ok(at);
        }
        position = at + 1;
    }
}

/// Position du prochain en-tête ADTS valide à partir de `from` ; `None` en fin de flux.
fn next_adts_frame(window: &mut Window, from: u64) -> io::Result<Option<u64>> {
    let mut position = from;
    loop {
        let bytes = window.get(position, 9)?;
        if bytes.len() < 7 {
            return Ok(None);
        }
        if parse_adts_header(bytes).is_some() {
            return Ok(Some(position));
        }
        let wanted = window.search_len();
        let chunk = window.get(position + 1, wanted)?;
        match chunk.windows(2).position(has_adts_sync) {
            Some(found) => position += 1 + found as u64,
            None if chunk.len() < 2 => return Ok(None),
            // Garder le dernier octet : il peut commencer une synchronisation.
            None => position += chunk.len() as u64,
        }
    }
}

/// Parcourt le flux et note chaque trame ADTS valide ; resynchronise sur les données parasites.
fn index_adts(window: &mut Window, start: u64) -> io::Result<Vec<(u64, u32, u8)>> {
    let mut frames = Vec::new();
    let mut position = start;
    loop {
        let bytes = window.get(position, 9)?;
        if bytes.len() < 7 {
            break;
        }
        match parse_adts_header(bytes) {
            Some(header) => {
                let end = position + header.frame_length as u64;
                // Trame tronquée en fin de fichier : ignorée.
                if window.get(position, header.frame_length)?.len() < header.frame_length {
                    break;
                }
                frames.push((position, header.frame_length as u32, header.header_length as u8));
                position = end;
            }
            None => {
                // Chercher la prochaine synchronisation (tag ID3v1/APE en fin, octets parasites).
                let chunk = window.get(position + 1, 64 * 1024)?;
                match chunk.windows(2).position(has_adts_sync) {
                    Some(found) => position += 1 + found as u64,
                    None if chunk.len() < 64 * 1024 => break,
                    None => position += chunk.len() as u64,
                }
            }
        }
    }
    Ok(frames)
}

/// En-tête ADIF : PCE obligatoire, puis les blocs bruts à partir de l'octet suivant.
fn parse_adif_header(bytes: &[u8]) -> io::Result<(AudioSpecificConfig, u64)> {
    let mut reader = BitReader::new(bytes);
    reader.skip_bits(32)?;
    if reader.read_bit()? {
        reader.skip_bits(72)?;
    }
    reader.skip_bits(2)?; // original_copy, home
    let constant_rate = reader.read_bit()?;
    reader.skip_bits(23)?; // bitrate
    let count = reader.read_bits(4)? + 1;
    let mut program = None;
    for _ in 0..count {
        if !constant_rate {
            reader.skip_bits(20)?; // adif_buffer_fullness
        }
        let pce = ProgramConfig::read(&mut reader)?;
        program.get_or_insert(pce);
    }
    reader.align_to_byte();
    let program = program.ok_or_else(|| invalid_data("PCE ADIF absent"))?;
    let sample_rate = *AAC_SAMPLE_RATES
        .get(usize::from(program.sampling_index))
        .ok_or_else(|| invalid_data("Fréquence ADIF invalide"))?;
    let config = AudioSpecificConfig {
        object_type: program.object_type + 1,
        sample_rate,
        channel_configuration: 0,
        channels: program.channels(),
        frame_length: 1024,
        sbr: false,
        ps: false,
        sbr_explicit: false,
        ps_explicit: false,
        extension_sample_rate: None,
        program_config: Some(program),
    };
    Ok((config, (reader.position() / 8) as u64))
}

impl AudioDecoder for RawAacDecoder {
    fn spec(&self) -> AudioSpec {
        PacketDecoder::spec(&self.decoder)
    }

    fn total_frames(&self) -> Option<u64> {
        match &self.layout {
            Layout::Adts(frames) => Some(frames.len() as u64 * self.frame_length),
            Layout::AdtsStream { .. } | Layout::Adif { .. } => None,
        }
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        loop {
            let decoded = match &self.layout {
                Layout::Adts(frames) => {
                    let Some(&(offset, length, header)) = frames.get(self.next as usize) else {
                        return Ok(None);
                    };
                    self.next += 1;
                    let payload = self.window.get(offset, length as usize)?;
                    let payload = &payload[usize::from(header)..];
                    // Une trame illisible est sautée, comme le font FFmpeg et Symphonia.
                    match self.decoder.decode(payload) {
                        Ok(block) => Some(block.frames),
                        Err(_) => None,
                    }
                }
                Layout::AdtsStream { .. } => {
                    let Some(at) = next_adts_frame(&mut self.window, self.next)? else {
                        return Ok(None);
                    };
                    let Some(header) = parse_adts_header(self.window.get(at, 9)?) else {
                        return Ok(None);
                    };
                    let payload = self.window.get(at, header.frame_length)?;
                    if payload.len() < header.frame_length {
                        // Trame tronquée à la fin du flux.
                        return Ok(None);
                    }
                    self.next = at + header.frame_length as u64;
                    let payload = &payload[header.header_length..];
                    match self.decoder.decode(payload) {
                        Ok(block) => Some(block.frames),
                        Err(_) => None,
                    }
                }
                Layout::Adif { .. } => {
                    let data = self.window.get(self.next, MAX_RAW_BLOCK)?;
                    if data.is_empty() {
                        return Ok(None);
                    }
                    let frames = match self.decoder.decode(data) {
                        Ok(block) => block.frames,
                        Err(_) => return Ok(None),
                    };
                    let consumed = self.decoder.consumed();
                    if consumed == 0 {
                        return Ok(None);
                    }
                    self.next += consumed as u64;
                    Some(frames)
                }
            };
            let Some(frames) = decoded else { continue };
            if self.silent > 0 {
                self.silent -= 1;
                continue;
            }
            if self.skip >= frames as u64 {
                self.skip -= frames as u64;
                continue;
            }
            let skip = std::mem::take(&mut self.skip) as usize;
            // Le bloc vient du dernier décodage : le reconstruire en sautant le début.
            return Ok(Some(self.decoder.last_block(skip)));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        match &self.layout {
            Layout::Adts(frames) => {
                let total = frames.len() as u64 * self.frame_length;
                let target = frame.min(total);
                let index = target / self.frame_length;
                // Une trame d'amorce reconstitue le recouvrement de la synthèse ; trois avec
                // SBR (bancs QMF, bande haute de la trame précédente).
                let preroll = if self.decoder.sbr_active() { 3 } else { 1 };
                let start = index.saturating_sub(preroll);
                if start == 0 {
                    self.decoder.restart();
                } else {
                    self.decoder.reset();
                }
                self.next = start;
                self.silent = index - start;
                self.skip = target - index * self.frame_length;
                Ok(target)
            }
            Layout::AdtsStream { first: data_start } | Layout::Adif { data_start } => {
                // Pas d'index : décodage depuis le début, échantillons sautés.
                self.decoder.restart();
                self.next = *data_start;
                self.silent = 0;
                self.skip = frame;
                Ok(frame)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn corpus(name: &str) -> Option<Vec<u8>> {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files");
        std::fs::read(root.join(name)).ok()
    }

    fn collect(decoder: &mut RawAacDecoder) -> Vec<f32> {
        let mut samples = Vec::new();
        while let Some(block) = decoder.next_block().unwrap() {
            samples.extend_from_slice(block.float_plane(0).unwrap());
        }
        samples
    }

    #[test]
    fn seeks_exactly_in_an_adts_stream() {
        let Some(data) = corpus("mutagen/tests/data/empty.aac") else { return };
        let mut linear = RawAacDecoder::from_source(Box::new(Cursor::new(data.clone()))).unwrap();
        assert_eq!(linear.total_frames(), Some(163_840));
        let all = collect(&mut linear);
        for target in [0u64, 1, 1023, 1024, 50_000, 163_839] {
            let mut decoder = RawAacDecoder::from_source(Box::new(Cursor::new(data.clone()))).unwrap();
            assert_eq!(decoder.seek(target).unwrap(), target);
            let after = collect(&mut decoder);
            assert_eq!(after.len(), all.len() - target as usize, "cible {target}");
            // Après l'amorce d'une trame, la synthèse rejoint le décodage linéaire.
            assert!(after.iter().zip(&all[target as usize..]).all(|(a, b)| (a - b).abs() < 1e-5), "cible {target}");
        }
    }

    #[test]
    fn decodes_adif_and_survives_truncation() {
        let Some(data) = corpus("mutagen/tests/data/adif.aac") else { return };
        let mut decoder = RawAacDecoder::from_source(Box::new(Cursor::new(data.clone()))).unwrap();
        assert!(!collect(&mut decoder).is_empty());
        for length in (0..data.len()).step_by(97) {
            if let Ok(mut decoder) = RawAacDecoder::from_source(Box::new(Cursor::new(data[..length].to_vec()))) {
                while let Ok(Some(_)) = decoder.next_block() {}
            }
        }
    }
}
