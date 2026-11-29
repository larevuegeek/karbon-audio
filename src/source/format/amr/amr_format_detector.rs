//! Fichier AMR au format de stockage (RFC 4867, section 5) : signature `#!AMR\n` (bande
//! étroite) ou `#!AMR-WB\n` (large bande), puis des trames d'un octet d'en-tête (type de
//! trame dans les bits 3 à 6, indicateur de qualité dans le bit 2) suivi de leurs données.
//! Les variantes multicanales (`#!AMR_MC1.0\n`) ne sont pas reconnues.

use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};

pub(crate) const AMR_NB_MAGIC: &[u8] = b"#!AMR\n";
pub(crate) const AMR_WB_MAGIC: &[u8] = b"#!AMR-WB\n";

// Appelé après reconnaissance du préfixe `#!AM` par le détecteur commun.
pub(crate) fn detect_amr_format(header: &[u8]) -> AudioFormatResult {
    if header.starts_with(AMR_NB_MAGIC) || header.starts_with(AMR_WB_MAGIC) {
        return AudioFormatResult::Detected(AudioFileFormat::Amr);
    }
    if header.len() < AMR_WB_MAGIC.len() && (AMR_NB_MAGIC.starts_with(&header[..header.len().min(6)]) || AMR_WB_MAGIC.starts_with(header)) {
        return AudioFormatResult::NeedMoreData { minimum_len: AMR_WB_MAGIC.len() };
    }
    AudioFormatResult::Unknown
}

/// Variante d'un fichier AMR reconnu.
pub(crate) fn amr_codec(header: &[u8]) -> AudioCodec {
    if header.starts_with(AMR_WB_MAGIC) { AudioCodec::AmrWb } else { AudioCodec::AmrNb }
}
