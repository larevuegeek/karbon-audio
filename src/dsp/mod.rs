//! Traitement du signal : égaliseur paramétrique (biquads en double précision), préréglages
//! graphiques, format Equalizer APO / AutoEQ, réduction multicanal → stéréo (BS.775), aussi
//! en décodeur ([`DownmixedDecoder`]), vitesse de lecture sans changer la hauteur (WSOLA).

mod biquad;
mod downmix;
mod downmixed_decoder;
mod equalized_decoder;
mod equalizer;
mod equalizer_apo;
mod equalizer_settings;
mod time_stretch;

pub use biquad::{Biquad, BiquadState, EqFilter};
pub use downmix::{downmix_stereo, stereo_coefficients};
pub use downmixed_decoder::DownmixedDecoder;
pub use equalized_decoder::EqualizedDecoder;
pub use equalizer::Equalizer;
pub use equalizer_apo::{ApoImport, parse_equalizer_apo, to_equalizer_apo};
pub use equalizer_settings::{DEFAULT_Q, EqBand, EqPreset, EqualizerSettings, GRAPHIC_FREQUENCIES, OCTAVE_Q};
pub use time_stretch::{MAX_SPEED, MIN_SPEED, TimeStretcher, is_normal_speed};

#[cfg(test)]
#[path = "downmix_tests.rs"]
mod downmix_tests;
#[cfg(test)]
#[path = "equalizer_tests.rs"]
mod equalizer_tests;
#[cfg(test)]
#[path = "equalizer_apo_tests.rs"]
mod equalizer_apo_tests;
