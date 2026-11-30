//! Traitement du signal : égaliseur paramétrique (biquads en double précision), préréglages
//! graphiques, format Equalizer APO / AutoEQ.

mod biquad;
mod equalized_decoder;
mod equalizer;
mod equalizer_apo;
mod equalizer_settings;

pub use biquad::{Biquad, BiquadState, EqFilter};
pub use equalized_decoder::EqualizedDecoder;
pub use equalizer::Equalizer;
pub use equalizer_apo::{ApoImport, parse_equalizer_apo, to_equalizer_apo};
pub use equalizer_settings::{DEFAULT_Q, EqBand, EqPreset, EqualizerSettings, GRAPHIC_FREQUENCIES, OCTAVE_Q};

#[cfg(test)]
#[path = "equalizer_tests.rs"]
mod equalizer_tests;
#[cfg(test)]
#[path = "equalizer_apo_tests.rs"]
mod equalizer_apo_tests;
