//! Parcours des blocs de métadonnées d'un FLAC natif jusqu'au début des trames.
//! Seuls STREAMINFO et SEEKTABLE sont chargés ; tags et images sont sautés avec `seek`.

use crate::source::codec::flac::{FlacStreamInfo, STREAM_INFO_LEN, parse_flac_stream_info};
use crate::tags::id3_detector::skip_id3_tag;
use std::io::{self, Read, Seek, SeekFrom};

const MAX_BLOCKS: usize = 4096;
/// 65 536 points de 18 octets suffisent largement (un point toutes les 10 s = 7 jours).
const MAX_SEEK_TABLE_LEN: u32 = 18 * 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlacSeekPoint {
    /// Premier échantillon de la trame visée.
    pub sample: u64,
    /// Position de la trame, relative au début de la première trame.
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct FlacMetadata {
    pub stream_info: FlacStreamInfo,
    pub seek_points: Vec<FlacSeekPoint>,
    /// Position de la première trame dans le fichier.
    pub audio_offset: u64,
    pub file_len: u64,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_flac_metadata(
    source: &mut (impl Read + Seek),
) -> io::Result<FlacMetadata> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut header = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut header)?;
    skip_id3_tag(source, &mut header)?;
    let start = source.stream_position()? - header.len() as u64;
    if !header.starts_with(b"fLaC") {
        return Err(invalid("Signature FLAC absente"));
    }

    // STREAMINFO d'abord : sans lui, aucun décodage n'est possible.
    let mut block_header = [0u8; 4];
    source.seek(SeekFrom::Start(start + 4))?;
    source.read_exact(&mut block_header)?;
    let length = u32::from_be_bytes([0, block_header[1], block_header[2], block_header[3]]);
    if block_header[0] & 0x7F != 0 || length as usize != STREAM_INFO_LEN {
        return Err(invalid("Le premier bloc FLAC doit être STREAMINFO"));
    }
    let mut content = [0u8; STREAM_INFO_LEN];
    source.read_exact(&mut content)?;
    let stream_info = parse_flac_stream_info(&content)?;
    let after_stream_info = start + 8 + STREAM_INFO_LEN as u64;

    let mut seek_points = Vec::new();
    let audio_offset = if block_header[0] & 0x80 != 0 {
        after_stream_info
    } else {
        match walk_blocks(source, after_stream_info, file_len, &mut seek_points) {
            Ok(offset) => offset,
            // Métadonnées incohérentes (taille fausse, bloc tronqué…) : le décodeur cherchera
            // la première trame valide après STREAMINFO, protégée par ses CRC.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                ) =>
            {
                seek_points.clear();
                after_stream_info
            }
            Err(error) => return Err(error),
        }
    };
    seek_points.sort_by_key(|point| point.sample);
    seek_points.dedup_by_key(|point| point.sample);
    Ok(FlacMetadata {
        stream_info,
        seek_points,
        audio_offset,
        file_len,
    })
}

/// Parcourt les blocs suivant STREAMINFO ; renvoie la position de la première trame.
fn walk_blocks(
    source: &mut (impl Read + Seek),
    mut position: u64,
    file_len: u64,
    seek_points: &mut Vec<FlacSeekPoint>,
) -> io::Result<u64> {
    for _ in 0..MAX_BLOCKS {
        source.seek(SeekFrom::Start(position))?;
        let mut block_header = [0u8; 4];
        source.read_exact(&mut block_header)?;
        let last = block_header[0] & 0x80 != 0;
        let kind = block_header[0] & 0x7F;
        let length = u32::from_be_bytes([0, block_header[1], block_header[2], block_header[3]]);
        let end = position + 4 + u64::from(length);
        if end > file_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Bloc de métadonnées FLAC au-delà du fichier",
            ));
        }
        match kind {
            0 => return Err(invalid("STREAMINFO FLAC répété")),
            3 if seek_points.is_empty() && length % 18 == 0 && length <= MAX_SEEK_TABLE_LEN => {
                let mut content = vec![0u8; length as usize];
                source.read_exact(&mut content)?;
                for point in content.chunks_exact(18) {
                    let sample = u64::from_be_bytes(point[0..8].try_into().unwrap());
                    // 0xFFFF… : point réservé, sans position.
                    if sample != u64::MAX {
                        let offset = u64::from_be_bytes(point[8..16].try_into().unwrap());
                        seek_points.push(FlacSeekPoint { sample, offset });
                    }
                }
            }
            127 => return Err(invalid("Type de bloc FLAC interdit")),
            _ => {}
        }
        position = end;
        if last {
            return Ok(position);
        }
    }
    Err(invalid("Trop de blocs de métadonnées FLAC"))
}
