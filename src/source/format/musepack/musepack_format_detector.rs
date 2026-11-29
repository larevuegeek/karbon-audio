//! Reconnaissance Musepack : `MP+` suivi de la version 7 (SV7), ou `MPCK` (SV8).

use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe `MP+` ou `MPCK` par le détecteur commun.
pub(crate) fn detect_musepack_format(header: &[u8]) -> AudioFormatResult {
    if header.starts_with(b"MPCK") {
        return AudioFormatResult::Detected(AudioFileFormat::Musepack);
    }
    match header.get(3) {
        None => AudioFormatResult::NeedMoreData { minimum_len: 4 },
        Some(version) if version & 0x0F == 7 => AudioFormatResult::Detected(AudioFileFormat::Musepack),
        // `MP+` d'une version inconnue : probablement Musepack, mais pas décodable.
        Some(_) => AudioFormatResult::Candidate(AudioFileFormat::Musepack),
    }
}
