//! Encodeurs : FLAC (sans perte, compressé), WAVE (PCM brut) et AAC-LC (avec perte, débit
//! réduit), pour le transcodage.
pub mod aac;
pub mod flac;
mod wav_encoder;
pub use wav_encoder::{WavSampleFormat, wav_header, write_wav_float, write_wav_int};
