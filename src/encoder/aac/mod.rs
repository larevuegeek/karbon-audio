//! Encodeur AAC-LC (trames ADTS), pour le streaming avec perte à débit réduit.
mod aac_analysis;
mod aac_channel;
mod aac_codebooks;
mod aac_encoder;
mod aac_psychoacoustic;
mod aac_quantizer;
pub use aac_encoder::{AacEncoder, AacEncoderSettings, supported_sample_rate};

#[cfg(test)]
#[path = "aac_encoder_tests.rs"]
mod tests;
