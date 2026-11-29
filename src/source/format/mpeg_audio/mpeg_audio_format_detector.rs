use super::super::{AudioFileFormat, AudioFormatResult};

pub(crate) fn detect_mpeg_audio_format(header: &[u8]) -> AudioFormatResult {
    if header.len() >= 4
        && header[0] == 0xFF
        && (header[1] & 0xE0) == 0xE0 // Synchronisation
        && (header[1] & 0x18) != 0x08 // Version non réservée
        && (header[1] & 0x06) != 0x00 // Layer non réservé
        && (header[2] & 0xF0) != 0xF0 // Indice de débit non interdit
        && (header[2] & 0x0C) != 0x0C // Indice de fréquence non réservé
        && (header[3] & 0x03) != 0x02
    // Emphase non réservée
    {
        // Le débit d'indice 0 (free format) reste accepté comme candidat.
        return AudioFormatResult::Candidate(AudioFileFormat::MpegAudio);
    }
    AudioFormatResult::Unknown
}
