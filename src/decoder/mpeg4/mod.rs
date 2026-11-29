//! Décodage des fichiers MPEG-4 (.m4a, .m4b, .mp4) : lecteur de conteneur + décodeur de paquets.
mod mpeg4_decoder;
mod mpeg4_packet_decoder;
pub use mpeg4_decoder::Mpeg4Decoder;

#[cfg(test)]
#[path = "mpeg4_decoder_tests.rs"]
mod tests;
