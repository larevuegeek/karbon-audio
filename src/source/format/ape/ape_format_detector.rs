//! Reconnaissance initiale Monkey's Audio, sans parcourir ses données compressées.
use crate::source::format::{AudioFileFormat, AudioFormatResult};

pub(crate) fn detect_ape_format(header: &[u8]) -> AudioFormatResult {
    if !header.starts_with(b"MAC ") {
        return AudioFormatResult::Unknown;
    }
    if header.len() < 6 {
        return AudioFormatResult::NeedMoreData { minimum_len: 6 };
    }
    let version = u16::from_le_bytes([header[4], header[5]]);
    // Les layouts anciens (3.80–3.97) et avec descripteur (3.98–3.99) diffèrent.
    if !(3800..=3990).contains(&version) {
        return AudioFormatResult::Candidate(AudioFileFormat::Ape);
    }
    if header.len() < 16 {
        return AudioFormatResult::NeedMoreData { minimum_len: 16 };
    }
    let valid = if version >= 3980 {
        let descriptor_len = u32::from_le_bytes(header[8..12].try_into().unwrap());
        let header_len = u32::from_le_bytes(header[12..16].try_into().unwrap());
        header[6..8] == [0, 0] && descriptor_len >= 52 && header_len >= 24
    } else {
        let compression = u16::from_le_bytes([header[6], header[7]]);
        let channels = u16::from_le_bytes([header[10], header[11]]);
        let sample_rate = u32::from_le_bytes(header[12..16].try_into().unwrap());
        matches!(compression, 1000 | 2000 | 3000 | 4000 | 5000) && channels > 0 && sample_rate > 0
    };
    if valid {
        AudioFormatResult::Detected(AudioFileFormat::Ape)
    } else {
        AudioFormatResult::Unknown
    }
}
