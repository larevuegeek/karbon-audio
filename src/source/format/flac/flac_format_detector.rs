use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_flac_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 8 {
        return AudioFormatResult::NeedMoreData { minimum_len: 8 };
    }

    // Le premier bit indique le dernier bloc ; les 7 autres donnent son type.
    let block_type = header[4] & 0x7F;

    // Le premier bloc doit être STREAMINFO (type 0), avec 34 octets de contenu.
    if block_type != 0 || header[5..8] != [0, 0, 34] {
        return AudioFormatResult::Unknown;
    }

    return AudioFormatResult::Detected(AudioFileFormat::Flac);
}
