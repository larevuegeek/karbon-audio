//! Localisation des échantillons d'un AIFF/AIFC PCM : chunk `COMM` puis chunk `SSND`.
//! AIFF est big-endian ; AIFC `sowt` stocke des entiers little-endian.

use crate::source::codec::pcm::{PcmEncoding, PcmLayout};
use crate::tags::id3_detector::skip_id3_tag;
use std::io::{self, Read, Seek, SeekFrom};

const MAX_CHUNKS: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Flottant étendu IEEE 754 sur 80 bits (fréquence AIFF) arrondi à l'entier.
pub(crate) fn extended_to_u32(bytes: &[u8; 10]) -> Option<u32> {
    let exponent = u16::from_be_bytes([bytes[0], bytes[1]]);
    let mantissa = u64::from_be_bytes(bytes[2..10].try_into().unwrap());
    if exponent & 0x8000 != 0 || mantissa == 0 {
        return None;
    }
    // valeur = mantisse × 2^(exposant - 16383 - 63)
    let shift = i32::from(exponent & 0x7FFF) - 16383 - 63;
    let value = if shift >= 0 {
        if shift > 0 {
            return None;
        }
        mantissa
    } else if shift <= -64 {
        0
    } else {
        // Arrondi au plus proche.
        let shift = (-shift) as u32;
        (mantissa >> shift) + ((mantissa >> (shift - 1)) & 1)
    };
    u32::try_from(value).ok().filter(|&rate| rate > 0)
}

pub(crate) fn read_aiff_layout(source: &mut (impl Read + Seek)) -> io::Result<PcmLayout> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut header = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut header)?;
    skip_id3_tag(source, &mut header)?;
    let start = source.stream_position()? - header.len() as u64;
    if header.len() < 12 || &header[..4] != b"FORM" {
        return Err(invalid("En-tête FORM absent"));
    }
    let compressed = match &header[8..12] {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => return Err(invalid("Type FORM non AIFF")),
    };
    let declared = u64::from(u32::from_be_bytes(header[4..8].try_into().unwrap()));
    let end = (start + 8).saturating_add(declared).min(file_len);

    let mut common = None;
    let mut sound = None;
    let mut position = start + 12;
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(8) > end {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        let mut chunk = [0u8; 8];
        source.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_be_bytes(chunk[4..8].try_into().unwrap()));
        let content = position + 8;
        match &chunk[..4] {
            b"COMM" => common = Some(read_common(source, length, compressed)?),
            b"SSND" => {
                if length < 8 {
                    return Err(invalid("Chunk SSND trop court"));
                }
                let mut fields = [0u8; 8];
                source.read_exact(&mut fields)?;
                // Décalage avant le premier échantillon (alignement de blocs, rarement non nul).
                let offset = u64::from(u32::from_be_bytes(fields[0..4].try_into().unwrap()));
                let data_offset = content + 8 + offset;
                let declared_len = (length - 8).saturating_sub(offset);
                let available = file_len.saturating_sub(data_offset);
                sound = Some((data_offset, declared_len.min(available)));
            }
            _ => {}
        }
        if let (Some((sample_rate, channels, encoding)), Some((data_offset, data_len))) = (common, sound) {
            let frame_len = u64::from(channels) * u64::from(PcmEncoding::bytes(encoding));
            return Ok(PcmLayout {
                sample_rate,
                channels,
                encoding,
                data_offset,
                data_len: data_len - data_len % frame_len,
            });
        }
        position = content.saturating_add(length).saturating_add(length & 1);
    }
    Err(invalid("Chunks COMM ou SSND absents"))
}

fn read_common(
    source: &mut impl Read,
    length: u64,
    compressed: bool,
) -> io::Result<(u32, u16, PcmEncoding)> {
    let required = if compressed { 22 } else { 18 };
    if length < required {
        return Err(invalid("Description COMM tronquée"));
    }
    let mut common = [0u8; 22];
    source.read_exact(&mut common[..required as usize])?;
    let channels = u16::from_be_bytes([common[0], common[1]]);
    let bits = u16::from_be_bytes([common[6], common[7]]);
    let sample_rate = extended_to_u32(common[8..18].try_into().unwrap())
        .ok_or_else(|| invalid("Fréquence AIFF invalide"))?;
    if channels == 0 {
        return Err(invalid("Nombre de canaux AIFF nul"));
    }
    let compression: &[u8] = if compressed { &common[18..22] } else { b"NONE" };
    // Les entiers occupent l'octet entier supérieur : 12 bits sont stockés sur 2 octets,
    // alignés à gauche ; nous rendons le conteneur complet, sans perte.
    let int_bytes = bits.div_ceil(8) as u8;
    let encoding = match compression {
        b"NONE" | b"twos" if (1..=32).contains(&bits) => PcmEncoding::Int {
            bytes: int_bytes,
            little_endian: false,
            unsigned: false,
        },
        b"sowt" if (1..=32).contains(&bits) => PcmEncoding::Int {
            bytes: int_bytes,
            little_endian: true,
            unsigned: false,
        },
        b"raw " if bits == 8 => PcmEncoding::Int {
            bytes: 1,
            little_endian: false,
            unsigned: true,
        },
        b"alaw" | b"ALAW" => PcmEncoding::Alaw,
        b"ulaw" | b"ULAW" => PcmEncoding::Mulaw,
        b"fl32" | b"FL32" => PcmEncoding::Float {
            bytes: 4,
            little_endian: false,
        },
        b"fl64" | b"FL64" => PcmEncoding::Float {
            bytes: 8,
            little_endian: false,
        },
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Compression AIFC non prise en charge",
            ));
        }
    };
    Ok((sample_rate, channels, encoding))
}
