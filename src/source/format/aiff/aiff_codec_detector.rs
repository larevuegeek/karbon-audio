//! Lecture bornée du premier COMM AIFF/AIFC ; aucun échantillon n'est chargé.
use crate::source::codec::AudioCodec;
use std::io::{self, Read, Seek, SeekFrom};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_aiff_codec(
    source: &mut (impl Read + Seek),
    start: u64,
    header: &[u8],
) -> io::Result<AudioCodec> {
    let size = u64::from(u32::from_be_bytes(header[4..8].try_into().unwrap()));
    let end = start
        .checked_add(8)
        .and_then(|offset| offset.checked_add(size))
        .ok_or_else(|| invalid("Taille FORM trop grande"))?;
    if end > source.seek(SeekFrom::End(0))? {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "FORM dépasse la fin du fichier",
        ));
    }
    let compressed = &header[8..12] == b"AIFC";
    let mut position = start + 12;
    for _ in 0..4096 {
        if position == end {
            return Ok(AudioCodec::Unknown);
        }
        if position > end || end - position < 8 {
            return Err(invalid("En-tête de chunk AIFF incomplet"));
        }
        source.seek(SeekFrom::Start(position))?;
        let mut chunk = [0; 8];
        source.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_be_bytes(chunk[4..8].try_into().unwrap()));
        let content = position + 8;
        let next = content
            .checked_add(length)
            .and_then(|offset| offset.checked_add(length & 1))
            .ok_or_else(|| invalid("Taille de chunk AIFF trop grande"))?;
        if next > end {
            return Err(invalid("Chunk AIFF hors des limites FORM"));
        }
        if &chunk[..4] == b"COMM" {
            let required = if compressed { 22 } else { 18 };
            if length < required {
                return Err(invalid("Description COMM tronquée"));
            }
            let mut common = [0; 22];
            source.read_exact(&mut common[..required as usize])?;
            let channels = u16::from_be_bytes([common[0], common[1]]);
            let bits = u16::from_be_bytes([common[6], common[7]]);
            // Fréquence positive et finie, codée en flottant étendu sur 80 bits.
            let exponent = u16::from_be_bytes([common[8], common[9]]);
            if channels == 0
                || exponent & 0x8000 != 0
                || exponent & 0x7FFF == 0
                || exponent & 0x7FFF == 0x7FFF
                || common[10..18] == [0; 8]
            {
                return Err(invalid("Paramètres COMM incohérents"));
            }
            let compression: &[u8] = if compressed { &common[18..22] } else { b"NONE" };
            return match compression {
                b"NONE" | b"twos" | b"sowt" if (1..=32).contains(&bits) => Ok(AudioCodec::Pcm),
                b"fl32" | b"FL32" if bits == 32 => Ok(AudioCodec::Pcm),
                b"alaw" | b"ALAW" => Ok(AudioCodec::G711Alaw),
                b"ulaw" | b"ULAW" => Ok(AudioCodec::G711Mulaw),
                b"fl64" | b"FL64" if bits == 64 => Ok(AudioCodec::Pcm),
                b"NONE" | b"twos" | b"sowt" | b"fl32" | b"FL32" | b"fl64" | b"FL64" => {
                    Err(invalid("Profondeur PCM AIFF incohérente"))
                }
                _ => Ok(AudioCodec::Unknown),
            };
        }
        position = next;
    }
    Ok(AudioCodec::Unknown)
}

#[cfg(test)]
#[path = "aiff_codec_detector_tests.rs"]
mod tests;
