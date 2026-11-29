use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_asf_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 16 {
        return AudioFormatResult::NeedMoreData { minimum_len: 16 };
    }

    if header.starts_with(&[
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ]) {
        return AudioFormatResult::Detected(AudioFileFormat::Asf);
    }

    return AudioFormatResult::Unknown;
}
