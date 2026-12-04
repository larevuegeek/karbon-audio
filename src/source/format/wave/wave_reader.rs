//! Localisation des échantillons d'un RIFF/WAVE : chunk `fmt ` et chunk `data`, dans
//! n'importe quel ordre. Les autres chunks (LIST, bext, id3…) sont sautés avec `seek`.

use crate::source::codec::pcm::{PcmEncoding, PcmLayout};
use crate::tags::id3_detector::skip_id3_tag;
use std::io::{self, Read, Seek, SeekFrom};

const MAX_CHUNKS: usize = 4096;
/// Plus grand chunk fmt lu (un WAVEFORMATEX ADPCM avec ses coefficients tient en 64 octets).
const MAX_FMT_LEN: u64 = 64 * 1024;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Contenu du chunk fmt et zone du chunk data.
pub(crate) struct WaveChunks {
    pub fmt: Vec<u8>,
    pub data_offset: u64,
    /// Octets de données présents dans le fichier (un fichier tronqué est lu jusqu'au bout).
    pub data_len: u64,
}

pub(crate) fn read_wave_chunks(source: &mut (impl Read + Seek)) -> io::Result<WaveChunks> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut header = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut header)?;
    skip_id3_tag(source, &mut header)?;
    let start = source.stream_position()? - header.len() as u64;
    let wide = header.starts_with(b"RF64") || header.starts_with(b"BW64");
    if header.len() < 12 || !(header.starts_with(b"RIFF") || wide) || &header[8..12] != b"WAVE" {
        return Err(invalid("En-tête RIFF/WAVE absent"));
    }
    // Une taille RIFF fausse est fréquente (enregistrement interrompu) : la fin physique prime.
    let mut declared = u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap()));
    // RF64/BW64 : tailles 64 bits du fichier et de `data` dans le chunk ds64.
    let mut wide_data_len = None;
    if wide {
        source.seek(SeekFrom::Start(start + 12))?;
        let mut ds64 = [0u8; 24];
        source.read_exact(&mut ds64)?;
        if &ds64[..4] != b"ds64" {
            return Err(invalid("Chunk ds64 absent d'un RF64"));
        }
        declared = u64::from_le_bytes(ds64[8..16].try_into().unwrap());
        wide_data_len = Some(u64::from_le_bytes(ds64[16..24].try_into().unwrap()));
    }
    // 0 ou 0xFFFFFFFF : taille inconnue (flux écrit au fil de l'eau), jusqu'à la fin physique.
    let end = if declared == 0 || (!wide && declared == u64::from(u32::MAX)) {
        file_len
    } else {
        (start + 8).saturating_add(declared).min(file_len)
    };

    let mut fmt = None;
    let mut data = None;
    let mut position = start + 12;
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(8) > end {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        let mut chunk = [0u8; 8];
        source.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        let content = position + 8;
        match &chunk[..4] {
            b"fmt " if fmt.is_none() => {
                let mut bytes = Vec::new();
                (&mut *source).take(length.min(MAX_FMT_LEN)).read_to_end(&mut bytes)?;
                fmt = Some(bytes);
            }
            b"data" if data.is_none() => {
                let available = file_len.saturating_sub(content);
                let unknown = length == 0 || length == u64::from(u32::MAX);
                let length = if length == u64::from(u32::MAX) && wide_data_len.is_some() {
                    wide_data_len.unwrap_or(0).min(available)
                } else if unknown {
                    available
                } else {
                    length.min(available)
                };
                data = Some((content, length));
                // Taille inconnue : les données vont jusqu'à la fin, rien ne les suit.
                if unknown && wide_data_len.is_none() {
                    break;
                }
            }
            _ => {}
        }
        if fmt.is_some() && data.is_some() {
            break;
        }
        // Taille impaire : l'octet de bourrage compte dans la position.
        position = content.saturating_add(length).saturating_add(length & 1);
    }
    match (fmt, data) {
        (Some(fmt), Some((data_offset, data_len))) => Ok(WaveChunks { fmt, data_offset, data_len }),
        (None, _) => Err(invalid("Chunk fmt WAVE absent")),
        (_, None) => Err(invalid("Chunk data WAVE absent")),
    }
}

pub(crate) fn read_wave_layout(source: &mut (impl Read + Seek)) -> io::Result<PcmLayout> {
    let chunks = read_wave_chunks(source)?;
    let (sample_rate, channels, encoding) = read_fmt_encoding(&mut chunks.fmt.as_slice(), chunks.fmt.len() as u64)?;
    let frame_len = u64::from(channels) * u64::from(encoding.bytes());
    Ok(PcmLayout {
        sample_rate,
        channels,
        encoding,
        data_offset: chunks.data_offset,
        data_len: chunks.data_len - chunks.data_len % frame_len,
    })
}

/// Fréquence, canaux et codage du chunk fmt ; partagé avec Wave64. Le champ octets par
/// seconde, souvent faux, n'est pas lu ; une résolution qui n'est pas un multiple de 8
/// (20 bits) occupe le conteneur d'octets entiers qui la suit.
pub(crate) fn read_fmt_encoding(source: &mut impl Read, length: u64) -> io::Result<(u32, u16, PcmEncoding)> {
    if length < 16 {
        return Err(invalid("Chunk fmt WAVE trop court"));
    }
    let mut format = [0u8; 40];
    let read = length.min(40) as usize;
    source.read_exact(&mut format[..read])?;
    let tag = u16::from_le_bytes([format[0], format[1]]);
    let channels = u16::from_le_bytes([format[2], format[3]]);
    let sample_rate = u32::from_le_bytes(format[4..8].try_into().unwrap());
    let align = u16::from_le_bytes([format[12], format[13]]);
    let bits = u16::from_le_bytes([format[14], format[15]]);
    let codec = if tag == 0xFFFE {
        if read < 40 {
            return Err(invalid("WAVEFORMATEXTENSIBLE tronqué"));
        }
        // Sous-format : les deux premiers octets du GUID portent le code classique.
        u16::from_le_bytes([format[24], format[25]])
    } else {
        tag
    };
    if channels == 0 || sample_rate == 0 || bits == 0 || bits > 64 {
        return Err(invalid("Paramètres PCM WAVE incohérents"));
    }
    let bytes = bits.div_ceil(8) as u8;
    // L'alignement fait foi pour la taille du conteneur de chaque échantillon.
    if u32::from(align) != u32::from(channels) * u32::from(bytes) {
        return Err(invalid("Alignement PCM WAVE incohérent"));
    }
    let encoding = match (codec, bytes) {
        (1, 1) => PcmEncoding::Int {
            bytes,
            little_endian: true,
            unsigned: true,
        },
        (1, 2..=4) => PcmEncoding::Int {
            bytes,
            little_endian: true,
            unsigned: false,
        },
        (3, 4 | 8) => PcmEncoding::Float {
            bytes,
            little_endian: true,
        },
        (6, 1) => PcmEncoding::Alaw,
        (7, 1) => PcmEncoding::Mulaw,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Codage WAVE non pris en charge",
            ));
        }
    };
    Ok((sample_rate, channels, encoding))
}
