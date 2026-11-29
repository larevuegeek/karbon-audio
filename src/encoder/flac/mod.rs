//! Encodeur FLAC (RFC 9639).
mod flac_encoder;
mod flac_lpc;
pub use flac_encoder::{FLAC_BLOCK_SIZE, FlacEncoder, FlacEncoderSettings};

#[cfg(test)]
#[path = "flac_encoder_tests.rs"]
mod tests;
