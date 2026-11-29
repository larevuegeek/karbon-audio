//! Parcours des chunks Wave64 : en-tête de 40 octets (GUID `riff`, taille du fichier sur
//! 64 bits, GUID `wave`), puis des chunks « GUID + taille 64 bits » alignés sur 8 octets.
//! La taille d'un chunk inclut ses 24 octets d'en-tête. Le contenu de `fmt` est celui du
//! WAVE classique : ses deux lecteurs sont réutilisés.

use crate::source::codec::AudioCodec;
use crate::source::codec::pcm::PcmLayout;
use crate::source::format::wave::{read_fmt_codec, read_fmt_encoding};
use std::io::{self, Read, Seek, SeekFrom};

/// Suffixe commun aux GUID des chunks WAVE de Wave64.
const WAVE_SUFFIX: [u8; 12] = [0xF3, 0xAC, 0xD3, 0x11, 0x8C, 0xD1, 0x00, 0xC0, 0x4F, 0x8E, 0xDB, 0x8A];

pub(crate) const RIFF_GUID: [u8; 16] = [
    b'r', b'i', b'f', b'f', 0x2E, 0x91, 0xCF, 0x11, 0xA5, 0xD6, 0x28, 0xDB, 0x04, 0xC1, 0x00, 0x00,
];
const WAVE_GUID: [u8; 16] = guid(*b"wave");
const FMT_GUID: [u8; 16] = guid(*b"fmt ");
const DATA_GUID: [u8; 16] = guid(*b"data");

const HEADER_LEN: u64 = 40;
const CHUNK_HEADER_LEN: u64 = 24;
const MAX_CHUNKS: usize = 4096;

const fn guid(name: [u8; 4]) -> [u8; 16] {
    let mut guid = [0; 16];
    let mut index = 0;
    while index < 16 {
        guid[index] = if index < 4 { name[index] } else { WAVE_SUFFIX[index - 4] };
        index += 1;
    }
    guid
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Contenu d'un chunk : position et longueur utile (bornée à la fin physique du fichier).
#[derive(Debug, Clone, Copy)]
struct Chunk {
    offset: u64,
    len: u64,
}

#[derive(Debug, Default)]
struct Chunks {
    fmt: Option<Chunk>,
    data: Option<Chunk>,
}

/// Repère `fmt` et `data`. Une taille de fichier fausse (enregistrement interrompu) est
/// fréquente : la fin physique prime, comme pour le WAVE.
fn find_chunks(source: &mut (impl Read + Seek), start: u64) -> io::Result<Chunks> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(start))?;
    let mut header = [0u8; HEADER_LEN as usize];
    source.read_exact(&mut header)?;
    if header[..16] != RIFF_GUID || header[24..40] != WAVE_GUID {
        return Err(invalid("En-tête Wave64 absent"));
    }
    let declared = u64::from_le_bytes(header[16..24].try_into().unwrap());
    let end = start.saturating_add(declared).min(file_len);

    let mut chunks = Chunks::default();
    let mut position = start + HEADER_LEN;
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(CHUNK_HEADER_LEN) > end {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        let mut chunk = [0u8; CHUNK_HEADER_LEN as usize];
        source.read_exact(&mut chunk)?;
        let size = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
        if size < CHUNK_HEADER_LEN {
            return Err(invalid("Taille de chunk Wave64 incohérente"));
        }
        let offset = position + CHUNK_HEADER_LEN;
        let found = Chunk { offset, len: (size - CHUNK_HEADER_LEN).min(file_len - offset) };
        if chunk[..16] == FMT_GUID {
            chunks.fmt.get_or_insert(found);
        } else if chunk[..16] == DATA_GUID {
            chunks.data = Some(found);
            // Les chunks utiles se trouvent avant les données ; inutile de parcourir la suite.
            break;
        }
        // Chaque chunk commence sur une frontière de 8 octets.
        position = position.saturating_add(size.saturating_add(7) & !7);
    }
    Ok(chunks)
}

/// Codec annoncé par le chunk `fmt`, sans lire d'échantillon.
pub(crate) fn read_w64_codec(source: &mut (impl Read + Seek), start: u64) -> io::Result<AudioCodec> {
    let Some(fmt) = find_chunks(source, start)?.fmt else {
        return Ok(AudioCodec::Unknown);
    };
    source.seek(SeekFrom::Start(fmt.offset))?;
    Ok(read_fmt_codec(source, fmt.len)?.0)
}

/// Description des échantillons pour le décodeur PCM.
pub(crate) fn read_w64_layout(source: &mut (impl Read + Seek)) -> io::Result<PcmLayout> {
    let chunks = find_chunks(source, 0)?;
    let fmt = chunks.fmt.ok_or_else(|| invalid("Chunk fmt Wave64 absent"))?;
    let data = chunks.data.ok_or_else(|| invalid("Chunk data Wave64 absent"))?;
    source.seek(SeekFrom::Start(fmt.offset))?;
    let (sample_rate, channels, encoding) = read_fmt_encoding(source, fmt.len)?;
    let frame_len = u64::from(channels) * u64::from(encoding.bytes());
    Ok(PcmLayout {
        sample_rate,
        channels,
        encoding,
        data_offset: data.offset,
        data_len: data.len - data.len % frame_len,
    })
}

#[cfg(test)]
#[path = "w64_reader_tests.rs"]
mod tests;
