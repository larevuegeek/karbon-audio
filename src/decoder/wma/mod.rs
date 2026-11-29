//! Décodage WMA (Windows Media Audio) dans un conteneur ASF : lecteur de paquets, choix de
//! la variante (v1, v2, Pro, Lossless, Voice) et décodeurs.
mod wma_decoder;
mod wma_lossless_decoder;
mod wma_packet_decoder;
mod wma_pro_decoder;
mod wma_pro_tables;
mod wma_tables;
mod wma_v2_decoder;
mod wma_vlc;
mod wma_voice_decoder;
mod wma_voice_tables;
mod wma_voice_transforms;
pub use wma_decoder::WmaDecoder;

#[cfg(test)]
#[path = "wma_decoder_tests.rs"]
mod tests;
