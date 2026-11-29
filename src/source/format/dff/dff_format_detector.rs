use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_dff_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 16 {
        return AudioFormatResult::NeedMoreData { minimum_len: 16 };
    }
    // DFF annonce une taille sur huit octets big-endian, incluant le type DSD.
    let chunk_size = u64::from_be_bytes([
        header[4], header[5], header[6], header[7], header[8], header[9], header[10], header[11],
    ]);
    if chunk_size < 4 || &header[12..16] != b"DSD " {
        return AudioFormatResult::Unknown;
    }

    return AudioFormatResult::Detected(AudioFileFormat::Dff);
}
