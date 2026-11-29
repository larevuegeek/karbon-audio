//! Reconnaissance Matroska / WebM : signature EBML, puis codec de la piste audio retenue.

use super::matroska_reader::read_segment;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::{self, Read, Seek};

pub(crate) const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

// Appelé après reconnaissance de la signature EBML ; le type de document (`matroska` ou
// `webm`) est vérifié avec le codec.
pub(crate) fn detect_matroska_format(header: &[u8]) -> AudioFormatResult {
    if header.starts_with(&EBML_MAGIC) {
        AudioFormatResult::Detected(AudioFileFormat::Matroska)
    } else {
        AudioFormatResult::Unknown
    }
}

/// Codec de la piste audio, sans charger l'index ni lire de bloc. Un document EBML d'un
/// autre type, ou sans piste audio, garde un codec inconnu.
pub(crate) fn read_matroska_codec(source: &mut (impl Read + Seek), start: u64) -> io::Result<AudioCodec> {
    match read_segment(source, start, false) {
        Ok(segment) => Ok(segment.track.audio_codec()),
        Err(error) if matches!(error.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidData) => {
            Ok(AudioCodec::Unknown)
        }
        Err(error) => Err(error),
    }
}
