//! Sony Wave64 : un RIFF/WAVE dont les identifiants sont des GUID de 16 octets et les
//! tailles des entiers 64 bits. Le GUID `riff` complet suffit à le reconnaître.

use super::w64_reader::RIFF_GUID;
use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe `riff` (minuscules) par le détecteur commun.
pub(crate) fn detect_w64_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 16 {
        return AudioFormatResult::NeedMoreData { minimum_len: 16 };
    }
    if header[..16] == RIFF_GUID {
        AudioFormatResult::Detected(AudioFileFormat::W64)
    } else {
        AudioFormatResult::Unknown
    }
}
