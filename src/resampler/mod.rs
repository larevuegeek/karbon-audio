//! Changement de fréquence d'échantillonnage (transcodage, sorties qui n'acceptent pas la fréquence native).
mod audio_resampler;
pub use audio_resampler::{AudioResampler, ResamplerQuality};
