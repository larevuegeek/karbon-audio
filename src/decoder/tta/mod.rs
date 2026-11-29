//! Décodeur TTA (True Audio) 1 : PCM entier 8, 16 et 24 bits, mono à multicanal, fichier
//! natif et Matroska `A_TTA1`. Le format chiffré par mot de passe n'est pas pris en charge.
mod tta_decoder;
mod tta_frame_decoder;
mod tta_packet_decoder;
#[cfg(test)]
mod tta_test_encoder;
pub use tta_decoder::TtaDecoder;
pub(crate) use tta_packet_decoder::{TtaPacketDecoder, samples_from_duration};

#[cfg(test)]
#[path = "tta_decoder_tests.rs"]
mod tests;
