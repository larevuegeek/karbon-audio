//! Encodeurs : FLAC (sans perte, compressé) et WAVE (PCM brut), pour le transcodage.
pub mod flac;
mod wav_encoder;
pub use wav_encoder::{WavSampleFormat, wav_header, write_wav_float, write_wav_int};
