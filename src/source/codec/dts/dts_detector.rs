//! DTS Core brut : contrôles du préfixe, en 16 ou 14 bits, big/little-endian.
//! Identification de famille seulement, sans validation de CRC ou d'extensions HD.
//! Le conteneur DTS-HD (`.dtshd`, chunk `DTSHDHDR` en tête) et le flux DTS-HD sans Core
//! (sous-flux d'extension en tête, Master Audio seul) sont rangés dans la même famille.
use super::dts_sync::{DTS_EXSS_SYNC, dts_extension_substream_size};
use crate::source::format::{AudioFileFormat, AudioFormatResult};

fn packing(header: &[u8]) -> Option<(bool, bool)> {
    match header.get(..4)? {
        [0x7F, 0xFE, 0x80, 0x01] => Some((false, false)),
        [0xFE, 0x7F, 0x01, 0x80] => Some((true, false)),
        [0x1F, 0xFF, 0xE8, 0x00] => Some((false, true)),
        [0xFF, 0x1F, 0x00, 0xE8] => Some((true, true)),
        _ => None,
    }
}

/// Signature du conteneur DTS-HD : premier chunk et sa taille sur 64 bits.
pub(crate) const DTS_HD_MAGIC: &[u8; 8] = b"DTSHDHDR";

pub(crate) fn has_dts_sync(header: &[u8]) -> bool {
    packing(header).is_some()
        || header.starts_with(DTS_HD_MAGIC)
        || header.starts_with(&DTS_EXSS_SYNC)
}

fn normalized_header(header: &[u8], little: bool, packed: bool) -> Option<[u8; 12]> {
    let mut result = [0; 12];
    if !packed {
        result.copy_from_slice(header.get(..12)?);
        if little {
            for pair in result.chunks_exact_mut(2) {
                pair.swap(0, 1);
            }
        }
        return Some(result);
    }
    // Chaque mot de 16 bits ne transporte que 14 bits utiles. Reconstituer
    // uniquement les 12 octets nécessaires, dans un tampon fixe sur la pile.
    let mut cache = 0u32;
    let mut available = 0;
    let mut output = 0;
    for pair in header.get(..14)?.chunks_exact(2) {
        let word = if little {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        };
        cache = (cache << 14) | u32::from(word & 0x3FFF);
        available += 14;
        while available >= 8 && output < result.len() {
            available -= 8;
            result[output] = (cache >> available) as u8;
            output += 1;
        }
    }
    Some(result)
}

fn bits(header: &[u8; 12], start: usize, count: usize) -> u32 {
    (start..start + count).fold(0, |value, bit| {
        (value << 1) | u32::from((header[bit / 8] >> (7 - bit % 8)) & 1)
    })
}

pub(crate) fn detect_dts_format(header: &[u8]) -> AudioFormatResult {
    if header.starts_with(&DTS_EXSS_SYNC) {
        // Sous-flux d'extension : tailles d'en-tête et de trame cohérentes.
        let Some(fields) = header.get(4..12) else {
            return AudioFormatResult::NeedMoreData { minimum_len: 12 };
        };
        let word = u64::from_be_bytes(fields.try_into().unwrap_or_default());
        let wide = (word >> 53) & 1 == 1;
        let (header_size, size) = if wide {
            (((word >> 41) & 0xFFF) + 1, ((word >> 21) & 0xF_FFFF) + 1)
        } else {
            (((word >> 45) & 0xFF) + 1, ((word >> 29) & 0xFFFF) + 1)
        };
        return if dts_extension_substream_size(header).is_some()
            && header_size >= 12
            && header_size <= size
        {
            AudioFormatResult::Detected(AudioFileFormat::Dts)
        } else {
            AudioFormatResult::Unknown
        };
    }
    if header.starts_with(DTS_HD_MAGIC) {
        let Some(size) = header.get(8..16) else {
            return AudioFormatResult::NeedMoreData { minimum_len: 16 };
        };
        // L'en-tête de fichier occupe au moins ses champs fixes (version, horodatage…).
        let size = u64::from_be_bytes(size.try_into().unwrap_or_default());
        return if (8..=1 << 20).contains(&size) {
            AudioFormatResult::Detected(AudioFileFormat::Dts)
        } else {
            AudioFormatResult::Unknown
        };
    }
    let Some((little, packed)) = packing(header) else {
        return AudioFormatResult::Unknown;
    };
    let minimum_len = if packed { 14 } else { 12 };
    let Some(header) = normalized_header(header, little, packed) else {
        return AudioFormatResult::NeedMoreData { minimum_len };
    };
    // Indices de bits dans l'en-tête normalisé, après les 32 bits de synchro :
    // déficit 33/5, blocs PCM 39/7, taille 46/14, mode 60/6, fréquence 66/4.
    let valid = header[..4] == [0x7F, 0xFE, 0x80, 0x01]
        && bits(&header, 33, 5) == 31
        && (bits(&header, 39, 7) + 1) % 8 == 0
        && bits(&header, 46, 14) + 1 >= 96
        && bits(&header, 60, 6) < 10
        && matches!(bits(&header, 66, 4), 1..=3 | 6..=8 | 11..=13)
        && bits(&header, 75, 1) == 0
        && bits(&header, 85, 2) != 3;
    if valid {
        AudioFormatResult::Detected(AudioFileFormat::Dts)
    } else {
        AudioFormatResult::Unknown
    }
}
