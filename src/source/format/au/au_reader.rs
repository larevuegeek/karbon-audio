//! Sun/NeXT AU (`.au`, `.snd`) : en-tête fixe big-endian de 24 octets, éventuellement suivi
//! d'une annotation, puis des échantillons entrelacés en big-endian.
//!
//! | Octets | Champ |
//! |---|---|
//! | 0–3 | `.snd` |
//! | 4–7 | position des données (≥ 24) |
//! | 8–11 | taille des données, `0xFFFFFFFF` si inconnue |
//! | 12–15 | codage |
//! | 16–19 | fréquence |
//! | 20–23 | canaux |

use crate::source::codec::AudioCodec;
use crate::source::codec::pcm::{PcmEncoding, PcmLayout};
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::{self, Read, Seek, SeekFrom};

pub(crate) const AU_MAGIC: &[u8; 4] = b".snd";
const HEADER_LEN: u32 = 24;
const UNKNOWN_SIZE: u32 = u32::MAX;

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// Codages pris en charge ; les ADPCM G.721/G.722/G.723 et les formats NeXT restent inconnus.
fn encoding(code: u32) -> Option<PcmEncoding> {
    let int = |bytes| PcmEncoding::Int { bytes, little_endian: false, unsigned: false };
    Some(match code {
        1 => PcmEncoding::Mulaw,
        2 => int(1),
        3 => int(2),
        4 => int(3),
        5 => int(4),
        6 => PcmEncoding::Float { bytes: 4, little_endian: false },
        7 => PcmEncoding::Float { bytes: 8, little_endian: false },
        27 => PcmEncoding::Alaw,
        _ => return None,
    })
}

// Appelé après reconnaissance de `.snd` par le détecteur commun.
pub(crate) fn detect_au_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 16 {
        return AudioFormatResult::NeedMoreData { minimum_len: 16 };
    }
    if be32(header, 4) < HEADER_LEN {
        return AudioFormatResult::Unknown;
    }
    AudioFormatResult::Detected(AudioFileFormat::Au)
}

/// Codec d'après les 16 premiers octets (le codage est à l'octet 12).
pub(crate) fn au_codec(header: &[u8]) -> AudioCodec {
    match header.get(12..16).map(|_| encoding(be32(header, 12))) {
        Some(Some(PcmEncoding::Mulaw)) => AudioCodec::G711Mulaw,
        Some(Some(PcmEncoding::Alaw)) => AudioCodec::G711Alaw,
        Some(Some(_)) => AudioCodec::Pcm,
        _ => AudioCodec::Unknown,
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_au_layout(source: &mut (impl Read + Seek)) -> io::Result<PcmLayout> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; HEADER_LEN as usize];
    source.read_exact(&mut header)?;
    if &header[..4] != AU_MAGIC {
        return Err(invalid("En-tête AU absent"));
    }
    let offset = be32(&header, 4);
    let size = be32(&header, 8);
    let encoding = encoding(be32(&header, 12))
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Codage AU non pris en charge"))?;
    let sample_rate = be32(&header, 16);
    let channels = u16::try_from(be32(&header, 20)).map_err(|_| invalid("Nombre de canaux AU incohérent"))?;
    if offset < HEADER_LEN || sample_rate == 0 || channels == 0 {
        return Err(invalid("Paramètres AU incohérents"));
    }
    let data_offset = u64::from(offset).min(file_len);
    // Taille inconnue (flux écrit en continu) ou fausse : la fin physique prime.
    let available = file_len - data_offset;
    let len = if size == UNKNOWN_SIZE { available } else { u64::from(size).min(available) };
    let frame_len = u64::from(channels) * u64::from(encoding.bytes());
    Ok(PcmLayout {
        sample_rate,
        channels,
        encoding,
        data_offset,
        data_len: len - len % frame_len,
    })
}

#[cfg(test)]
#[path = "au_reader_tests.rs"]
mod tests;
