//! Lecture sur carte son : contrat commun, conversions de formats et un backend par système.
mod audio_output;
mod dop_encoder;
#[cfg_attr(target_os = "macos", allow(dead_code))] // CoreAudio passe toujours par le mixeur flottant
mod format_candidates;
mod output_factory;
mod period_buffer;
pub(crate) mod sample_converter;

#[cfg(target_os = "linux")]
mod alsa_ffi;
#[cfg(target_os = "linux")]
mod alsa_output;
#[cfg(target_os = "macos")]
mod coreaudio_ffi;
#[cfg(target_os = "macos")]
mod coreaudio_output;
#[cfg(target_os = "windows")]
mod wasapi_ffi;
#[cfg(target_os = "windows")]
mod wasapi_output;

pub use audio_output::*;
pub use output_factory::{list_output_devices, open_audio_output, output_backend_name, resolve_output_device};
