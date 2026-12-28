use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_wave_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 12 {
        return AudioFormatResult::NeedMoreData { minimum_len: 12 };
    }

    // La taille RIFF inclut au moins les quatre octets du type WAVE ; 0, jamais écrite (flux).
    // RF64/BW64 (WAVE 64 bits) : taille à 0xFFFFFFFF, la vraie est dans le chunk ds64.
    let chunk_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let wide = !header.starts_with(b"RIFF");
    if (!wide && (1..4).contains(&chunk_size)) || &header[8..12] != b"WAVE" {
        return AudioFormatResult::Unknown;
    }

    return AudioFormatResult::Detected(AudioFileFormat::Wave);
}
