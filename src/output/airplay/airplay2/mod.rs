//! AirPlay 2 (à l'essai) : association HomeKit, RTSP chiffré, son en temps réel ALAC 16 bits
//! 44,1 kHz sur l'horloge NTP. Désactivé tant qu'`AirplayOptions::airplay2` est faux.
pub(crate) mod airplay2_channel;
pub(crate) mod airplay2_connection;
mod airplay2_credentials;
mod airplay2_device;
mod airplay2_endpoint;
mod airplay2_events;
#[cfg(test)]
mod airplay2_fake_receiver;
mod airplay2_pairing;
mod airplay2_plist;
mod airplay2_report;
pub(crate) mod airplay2_route;
mod airplay2_tlv;

pub use airplay2_credentials::AirplayCredentials;
pub use airplay2_device::{Airplay2Access, Airplay2Device};
pub use airplay2_endpoint::{AirplayEndpoint, AirplayOptions, discover_airplay_endpoints};
pub use airplay2_pairing::AirplayPairing;
pub use airplay2_report::{Airplay2Report, Airplay2Step};
