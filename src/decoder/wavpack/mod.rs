//! Décodeur WavPack 4 et 5 : PCM entier (8 à 32 bits) et flottant, sans perte ou hybride
//! (sans le fichier de correction .wvc), mono à multicanal, et DSD (modes brut, « fast » et
//! « high »). Écrit d'après la description du format ; chaque bloc est contrôlé par sa
//! somme de contrôle.
mod wavpack_block_decoder;
mod wavpack_decoder;
mod wavpack_decorrelation;
mod wavpack_dsd;
mod wavpack_frame_decoder;
mod wavpack_math;
mod wavpack_packet_decoder;
#[cfg(test)]
mod wavpack_test_encoder;
mod wavpack_words;
pub use wavpack_decoder::WavPackDecoder;
pub(crate) use wavpack_packet_decoder::WavPackPacketDecoder;

#[cfg(test)]
#[path = "wavpack_decoder_tests.rs"]
mod tests;
