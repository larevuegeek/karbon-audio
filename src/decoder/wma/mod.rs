//! Décodage WMA (Windows Media Audio) dans un conteneur ASF : lecteur de paquets et lien vers
//! les décodeurs v1, v2, Pro, Lossless et Voice du crate `karbon-audio-lgpl` (feature `wma`).
mod wma_decoder;
pub use wma_decoder::WmaDecoder;

#[cfg(test)]
#[path = "wma_decoder_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "wma_real_files_tests.rs"]
mod real_files_tests;
