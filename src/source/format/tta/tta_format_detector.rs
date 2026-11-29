//! Reconnaissance TTA : signature `TTA1` et champs cohérents dans les 14 premiers octets.

use super::tta_header::{FORMAT_ENCRYPTED, FORMAT_SIMPLE};
use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe `TTA1` par le détecteur commun.
pub(crate) fn detect_tta_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 14 {
        return AudioFormatResult::NeedMoreData { minimum_len: 14 };
    }
    let u16_at = |offset: usize| u16::from_le_bytes([header[offset], header[offset + 1]]);
    let rate = u32::from_le_bytes(header[10..14].try_into().unwrap());
    let format = u16_at(4);
    if matches!(format, FORMAT_SIMPLE | FORMAT_ENCRYPTED) && u16_at(6) > 0 && (1..=32).contains(&u16_at(8)) && rate > 0 {
        AudioFormatResult::Detected(AudioFileFormat::Tta)
    } else {
        AudioFormatResult::Unknown
    }
}
