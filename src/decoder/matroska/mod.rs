//! Décodage des fichiers Matroska / WebM (.mka, .mkv, .webm) : lecteur de conteneur +
//! décodeur de paquets.
mod matroska_decoder;
mod matroska_packet_decoder;
pub use matroska_decoder::MatroskaDecoder;
