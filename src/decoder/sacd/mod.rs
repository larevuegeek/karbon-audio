//! Décodeur d'images disque SACD (.iso) : zones stéréo et multicanal, trames DST (via le
//! décodeur DST du DSDIFF) ou DSD brut.
mod sacd_decoder;
pub use sacd_decoder::SacdDecoder;

#[cfg(test)]
#[path = "sacd_decoder_tests.rs"]
pub(crate) mod tests;
