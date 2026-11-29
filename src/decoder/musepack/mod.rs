//! Décodeur Musepack SV7 et SV8 : 32 sous-bandes requantifiées puis synthétisées en virgule
//! flottante. Portage de libmpcdec (Copyright (c) 2005-2009, The Musepack Development Team,
//! licence BSD reproduite dans `musepack_tables.rs` et dans le fichier NOTICE du dépôt).
mod musepack_decoder;
mod musepack_frame;
mod musepack_huffman;
mod musepack_synthesis;
mod musepack_tables;
pub use musepack_decoder::MusepackDecoder;

#[cfg(test)]
#[path = "musepack_decoder_tests.rs"]
mod tests;
