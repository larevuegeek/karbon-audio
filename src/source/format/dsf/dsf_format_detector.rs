use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_dsf_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 12 {
        return AudioFormatResult::NeedMoreData { minimum_len: 12 };
    }

    // Le premier chunk DSF mesure toujours 28 octets, en little-endian.
    if header[4..12] != [28, 0, 0, 0, 0, 0, 0, 0] {
        return AudioFormatResult::Unknown;
    }

    return AudioFormatResult::Detected(AudioFileFormat::Dsf);
}
