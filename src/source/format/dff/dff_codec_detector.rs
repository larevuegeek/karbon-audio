//! Compression annoncée dans PROP/SND /CMPR du DSDIFF.
//! Les tailles excluent l'en-tête ; un contenu impair est suivi d'un octet de bourrage.

use std::io::{self, Read, Seek, SeekFrom};

use crate::source::codec::AudioCodec;

const MAX_CHUNKS: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

struct Chunk {
    id: [u8; 4],
    size: u64,
    content: u64,
    next: u64,
}

fn read_chunk(source: &mut (impl Read + Seek), position: u64, end: u64) -> io::Result<Chunk> {
    if position > end || end - position < 12 {
        return Err(invalid("En-tête de chunk DFF incomplet"));
    }
    source.seek(SeekFrom::Start(position))?;
    let mut bytes = [0; 12];
    source.read_exact(&mut bytes)?;
    let size = u64::from_be_bytes(bytes[4..].try_into().unwrap());
    let content = position + 12;
    let next = content
        .checked_add(size)
        .and_then(|value| value.checked_add(size & 1))
        .ok_or_else(|| invalid("Taille de chunk DFF trop grande"))?;
    if next > end {
        return Err(invalid("Chunk DFF hors des limites de son parent"));
    }
    Ok(Chunk {
        id: bytes[..4].try_into().unwrap(),
        size,
        content,
        next,
    })
}

pub(crate) fn read_dff_codec(
    source: &mut (impl Read + Seek),
    start: u64,
    header: &[u8],
) -> io::Result<AudioCodec> {
    // L'appelant a déjà reconnu FRM8 / DSD et sa taille minimale de 4.
    let size = u64::from_be_bytes(header[4..12].try_into().unwrap());
    let end = start
        .checked_add(12)
        .and_then(|value| value.checked_add(size))
        .ok_or_else(|| invalid("Taille DFF trop grande"))?;
    if end > source.seek(SeekFrom::End(0))? {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "DFF dépasse la fin du fichier",
        ));
    }
    let mut position = start + 16;
    // Un seul budget partagé entre le niveau principal et les propriétés.
    let mut remaining = MAX_CHUNKS;
    while position < end && remaining > 0 {
        remaining -= 1;
        let chunk = read_chunk(source, position, end)?;
        if &chunk.id == b"PROP" {
            if chunk.size < 4 {
                return Err(invalid("Chunk PROP DFF sans type"));
            }
            let mut property_type = [0; 4];
            source.read_exact(&mut property_type)?;
            if &property_type == b"SND " {
                let property_end = chunk.content + chunk.size;
                let mut property_position = chunk.content + 4;
                while property_position < property_end && remaining > 0 {
                    remaining -= 1;
                    let property = read_chunk(source, property_position, property_end)?;
                    if &property.id == b"CMPR" {
                        if property.size < 5 {
                            return Err(invalid("Chunk CMPR DFF trop court"));
                        }
                        // Identifiant + longueur du nom. Le nom n'identifie pas le codec.
                        let mut compression = [0; 5];
                        source.read_exact(&mut compression)?;
                        if 5 + u64::from(compression[4]) > property.size {
                            return Err(invalid("Nom de compression DFF hors du chunk CMPR"));
                        }
                        return Ok(match &compression[..4] {
                            b"DSD " => AudioCodec::Dsd,
                            b"DST " => AudioCodec::Dst,
                            _ => AudioCodec::Unknown,
                        });
                    }
                    property_position = property.next;
                }
            }
        }
        // Les échantillons et les propriétés non nécessaires ne sont pas chargés.
        position = chunk.next;
    }
    Ok(AudioCodec::Unknown)
}

#[cfg(test)]
#[path = "dff_codec_detector_tests.rs"]
mod tests;
