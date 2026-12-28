//! Sortie AirPlay 1 (RAOP) : découverte Bonjour, session RTSP, ALAC 16 bits 44,1 kHz,
//! chiffrement AES/RSA des AirPort. AirPlay 2 (à l'essai, éteint par défaut) : `airplay2`.
mod airplay2;
mod airplay_alac;
mod airplay_crypto;
mod airplay_device;
mod airplay_failure;
mod airplay_mdns;
mod airplay_output;
mod airplay_rtsp;
mod airplay_session;
mod airplay_volume;

pub use airplay_device::{AirplayDevice, AirplayDisplay, AirplayEncryption, discover_airplay_devices, discover_airplay_devices_on};
pub use airplay_failure::AirplayFailure;
pub use airplay_output::AirplayTarget;
pub use airplay_session::NowPlaying;
pub use airplay2::{Airplay2Access, Airplay2Device, Airplay2Report, Airplay2Step, AirplayCredentials, AirplayEndpoint, AirplayOptions, AirplayPairing, discover_airplay_endpoints};
