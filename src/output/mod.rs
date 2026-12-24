//! Lecture sur carte son : contrat commun, conversions de formats et un backend par système.
#[cfg(feature = "airplay")]
pub mod airplay;
mod audio_output;
mod device_capabilities;
// Décisions et rendu temps réel de la sortie CoreAudio exclusive : purs, testés partout.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod coreaudio_plan;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod coreaudio_render;
mod dop_encoder;
#[cfg_attr(target_os = "macos", allow(dead_code))] // CoreAudio n'en prend que `hardware_rate`
mod format_candidates;
mod output_details;
mod output_factory;
mod period_buffer;
// Formats et canaux de la sortie PulseAudio : purs, testés partout.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod pulse_plan;
pub(crate) mod sample_converter;

#[cfg(target_os = "linux")]
mod alsa_ffi;
#[cfg(target_os = "linux")]
mod alsa_output;
#[cfg(target_os = "linux")]
mod pulse_ffi;
#[cfg(target_os = "linux")]
mod pulse_output;
#[cfg(target_os = "macos")]
mod coreaudio_ffi;
#[cfg(target_os = "macos")]
mod coreaudio_output;
#[cfg(target_os = "windows")]
mod wasapi_ffi;
#[cfg(target_os = "windows")]
mod wasapi_output;

pub use audio_output::*;
pub use device_capabilities::DeviceCapabilities;
pub use output_details::{DeviceBus, OutputDeviceDetails};
pub use output_factory::{
    device_capabilities, find_output_device, list_output_details, list_output_devices, open_audio_output, output_backend_name,
    resolve_output_device,
};
