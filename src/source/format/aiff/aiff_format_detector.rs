use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_aiff_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 12 {
        return AudioFormatResult::NeedMoreData { minimum_len: 12 };
    }

    // AIFF utilise le big-endian ; la taille inclut les quatre octets du type.
    let chunk_size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    if chunk_size < 4 || (&header[8..12] != b"AIFF" && &header[8..12] != b"AIFC") {
        return AudioFormatResult::Unknown;
    }

    return AudioFormatResult::Detected(AudioFileFormat::Aiff);
}
