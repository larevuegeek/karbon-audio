use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_ogg_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 6 {
        return AudioFormatResult::NeedMoreData { minimum_len: 6 };
    }

    // L'octet 4 indique la version du conteneur Ogg : nous gérons la version 0.
    if header[4] != 0 {
        return AudioFormatResult::Unknown;
    }

    // Seuls les trois bits de droite correspondent aux drapeaux Ogg connus.
    if (header[5] & 0xF8) != 0 {
        return AudioFormatResult::Unknown;
    }

    return AudioFormatResult::Detected(AudioFileFormat::Ogg);
}
