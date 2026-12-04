//! Codec annoncé par le chunk fmt du RIFF/WAVE classique (little-endian).
//! Aucun échantillon audio n'est lu ; RF64, BW64 et RIFX restent à gérer.

use std::io::{self, Read, Seek, SeekFrom};

use crate::source::codec::dts::{DtsSequence, find_dts_frame_sequence};
use crate::source::codec::{AudioCodec, ac3};

/// Début du chunk data examiné : rafales SPDIF et première synchronisation DTS (DTS-CD).
const DATA_SEARCH_LEN: usize = 4096;
/// Lecture maximale pour confirmer une suite de trames DTS.
const DTS_PROBE_LIMIT: usize = 96 * 1024;

const MAX_CHUNKS: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_wave_codec(
    source: &mut (impl Read + Seek),
    start: u64,
    header: &[u8],
) -> io::Result<AudioCodec> {
    // L'appelant a déjà vérifié RIFF + WAVE et fourni au moins 12 octets.
    let mut size = u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap()));
    if !header.starts_with(b"RIFF") {
        // RF64/BW64 : taille RIFF sur 64 bits dans le chunk ds64, juste après WAVE.
        source.seek(SeekFrom::Start(start + 12))?;
        let mut ds64 = [0u8; 16];
        source.read_exact(&mut ds64)?;
        if &ds64[..4] != b"ds64" || u32::from_le_bytes(ds64[4..8].try_into().unwrap()) < 24 {
            return Err(invalid("Chunk ds64 absent d'un RF64"));
        }
        size = u64::from_le_bytes(ds64[8..16].try_into().unwrap());
    }
    let file_len = source.seek(SeekFrom::End(0))?;
    // 0 ou 0xFFFFFFFF : taille inconnue (flux écrit au fil de l'eau), jusqu'à la fin physique.
    if size == 0 || (header.starts_with(b"RIFF") && size == u64::from(u32::MAX)) {
        size = file_len.saturating_sub(start + 8);
    }
    let declared_end = start
        .checked_add(8)
        .and_then(|value| value.checked_add(size))
        .ok_or_else(|| invalid("Taille RIFF trop grande"))?;
    // Fichier tronqué (copie interrompue) : lu jusqu'à sa fin réelle.
    let truncated = declared_end > file_len;
    let end = declared_end.min(file_len);
    let mut position = start + 12;
    for _ in 0..MAX_CHUNKS {
        if position == end {
            return Ok(AudioCodec::Unknown);
        }
        if position > end || end - position < 8 {
            let kind = if truncated { io::ErrorKind::UnexpectedEof } else { io::ErrorKind::InvalidData };
            return Err(io::Error::new(kind, "En-tête de chunk WAVE incomplet"));
        }
        let mut chunk = [0; 8];
        source.seek(SeekFrom::Start(position))?;
        source.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        let content = position + 8;
        let next = content
            .checked_add(length)
            .and_then(|value| value.checked_add(length & 1))
            .ok_or_else(|| invalid("Taille de chunk WAVE trop grande"))?;
        if next > end {
            // Données coupées par la fin du fichier : rien ne peut les suivre.
            if &chunk[..4] == b"data" {
                return Ok(AudioCodec::Unknown);
            }
            let kind = if truncated { io::ErrorKind::UnexpectedEof } else { io::ErrorKind::InvalidData };
            return Err(io::Error::new(kind, "Chunk WAVE hors des limites RIFF"));
        }
        if &chunk[..4] == b"fmt " {
            let (codec, spdif_candidate) = read_fmt_codec(source, length)?;
            if spdif_candidate {
                // PCM 16 bits stéréo : peut porter des rafales AC-3 / E-AC-3 (IEC 61937) ou un
                // flux DTS déguisé (DTS-CD).
                if let Some(codec) = probe_data(source, next, end)? {
                    return Ok(codec);
                }
            }
            return Ok(codec);
        }
        // Taille impaire : le bourrage compte dans la position, pas dans length.
        position = next;
    }
    // Budget atteint : aucun fmt exploitable, ne pas charger tout le fichier.
    Ok(AudioCodec::Unknown)
}

/// Début du chunk `data` suivant `position` : rafales SPDIF AC-3 / E-AC-3, puis suite de
/// trames DTS (comme la sonde de référence). `None` : du PCM ordinaire.
fn probe_data(source: &mut (impl Read + Seek), mut position: u64, end: u64) -> io::Result<Option<AudioCodec>> {
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(8) > end {
            return Ok(None);
        }
        let mut chunk = [0; 8];
        source.seek(SeekFrom::Start(position))?;
        source.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        let content = position + 8;
        if &chunk[..4] == b"data" {
            let available = length.min(end - content);
            let first = (DATA_SEARCH_LEN as u64 + 24).min(available);
            let mut window = Vec::new();
            (&mut *source).take(first).read_to_end(&mut window)?;
            if let Some(codec) = ac3::spdif_codec(&window) {
                return Ok(Some(codec));
            }
            let dts = match find_dts_frame_sequence(&window, DATA_SEARCH_LEN) {
                DtsSequence::Found { .. } => true,
                DtsSequence::NeedMoreData { len } if window.len() as u64 == first => {
                    // Une trame plausible : lire de quoi confirmer la suite, sans dépasser data.
                    let target = (len.min(DTS_PROBE_LIMIT) as u64).min(available);
                    let missing = target.saturating_sub(window.len() as u64);
                    (&mut *source).take(missing).read_to_end(&mut window)?;
                    matches!(find_dts_frame_sequence(&window, DATA_SEARCH_LEN), DtsSequence::Found { .. })
                }
                _ => false,
            };
            return Ok(dts.then_some(AudioCodec::Dts));
        }
        position = content.saturating_add(length).saturating_add(length & 1);
    }
    Ok(None)
}

/// Codec du chunk fmt, et vrai s'il s'agit de PCM 16 bits stéréo (support possible du SPDIF).
/// Partagé avec Wave64, dont le chunk fmt a le même contenu.
pub(crate) fn read_fmt_codec(source: &mut impl Read, length: u64) -> io::Result<(AudioCodec, bool)> {
    if length < 16 {
        return Err(invalid("Chunk fmt WAVE trop court"));
    }
    let mut format = [0; 16];
    source.read_exact(&mut format)?;
    let tag = u16::from_le_bytes([format[0], format[1]]);
    let mut valid_bits = None;
    let codec_tag = if tag == 0xFFFE {
        if length < 40 {
            return Err(invalid("WAVEFORMATEXTENSIBLE tronqué"));
        }
        let mut extension = [0; 24];
        source.read_exact(&mut extension)?;
        let size = u64::from(u16::from_le_bytes([extension[0], extension[1]]));
        if size < 22 || 18 + size > length {
            return Err(invalid("Longueur d'extension fmt incohérente"));
        }
        // GUID complet : Data1 est little-endian, le suffixe doit aussi correspondre.
        const GUID_SUFFIX: [u8; 12] = [0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];
        if extension[12..24] != GUID_SUFFIX {
            return Ok((AudioCodec::Unknown, false));
        }
        valid_bits = Some(u16::from_le_bytes([extension[2], extension[3]]));
        u32::from_le_bytes(extension[8..12].try_into().unwrap())
    } else {
        u32::from(tag)
    };
    // 0x2000 : flux AC-3 dans le chunk data.
    if codec_tag == 0x2000 {
        return Ok((AudioCodec::Ac3, false));
    }
    let channels = u16::from_le_bytes([format[2], format[3]]);
    let rate = u32::from_le_bytes(format[4..8].try_into().unwrap());
    let align = u16::from_le_bytes([format[12], format[13]]);
    let bits = u16::from_le_bytes([format[14], format[15]]);
    // ADPCM Microsoft (2) et IMA (0x11) : blocs de `align` octets, 4 bits par échantillon.
    if matches!(codec_tag, 2 | 0x11) {
        let readable = (1..=2).contains(&channels) && rate > 0 && bits == 4 && align > 0;
        return Ok((if readable { AudioCodec::Adpcm } else { AudioCodec::Unknown }, false));
    }
    if !matches!(codec_tag, 1 | 3 | 6 | 7) {
        return Ok((AudioCodec::Unknown, false));
    }
    // Le champ octets par seconde, souvent faux, est ignoré ; une résolution qui n'est pas un
    // multiple de 8 (20 bits) occupe le conteneur d'octets entiers qui la suit.
    if channels == 0
        || rate == 0
        || bits == 0
        || bits > 64
        || u64::from(align) != u64::from(channels) * u64::from(bits.div_ceil(8))
        || valid_bits.is_some_and(|value| value > bits)
    {
        return Err(invalid("Paramètres PCM WAVE incohérents"));
    }
    if codec_tag == 3 && bits != 32 && bits != 64 {
        return Ok((AudioCodec::Unknown, false));
    }
    // G.711 : un octet compandé par échantillon.
    match codec_tag {
        6 if bits == 8 => return Ok((AudioCodec::G711Alaw, false)),
        7 if bits == 8 => return Ok((AudioCodec::G711Mulaw, false)),
        6 | 7 => return Ok((AudioCodec::Unknown, false)),
        _ => {}
    }
    // Pcm reste une famille générale : entier/flottant seront exposés plus tard.
    Ok((AudioCodec::Pcm, codec_tag == 1 && channels == 2 && bits == 16))
}

#[cfg(test)]
#[path = "wave_codec_detector_tests.rs"]
mod tests;
