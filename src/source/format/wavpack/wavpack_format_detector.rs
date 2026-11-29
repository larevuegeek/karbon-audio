//! Reconnaissance WavPack : un en-tête de bloc `wvpk` valide en tête du fichier.

use super::wavpack_block::{BLOCK_HEADER_LEN, BlockHeader};
use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe `wvpk` par le détecteur commun.
pub(crate) fn detect_wavpack_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 10 {
        return AudioFormatResult::NeedMoreData { minimum_len: 10 };
    }
    let version = u16::from_le_bytes([header[8], header[9]]);
    if !(0x402..=0x410).contains(&version) {
        return AudioFormatResult::Unknown;
    }
    if header.len() < BLOCK_HEADER_LEN {
        // Taille et version cohérentes : la sonde initiale (16 octets) s'en contente.
        return AudioFormatResult::Detected(AudioFileFormat::WavPack);
    }
    match BlockHeader::parse(header) {
        Some(_) => AudioFormatResult::Detected(AudioFileFormat::WavPack),
        None => AudioFormatResult::Unknown,
    }
}
