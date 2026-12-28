//! Choix entre AirPlay 2 et AirPlay 1 pour un appareil qui accepte peut-être les deux.

use super::airplay2_connection;
use super::airplay2_device::Airplay2Device;
use super::airplay2_endpoint::AirplayOptions;
use super::airplay2_report::Journal;
use crate::output::airplay::airplay_device::AirplayDevice;
use crate::output::airplay::airplay_failure::AirplayFailure;
use crate::output::airplay::airplay_session::Session;
use crate::output::airplay::airplay_volume::DeviceVolume;
use std::io;
use std::sync::Arc;

pub(crate) struct Airplay2Route {
    pub(crate) device: Airplay2Device,
    pub(crate) options: AirplayOptions,
    /// Le même appareil en AirPlay 1.
    pub(crate) fallback: Option<AirplayDevice>,
    pub(crate) journal: Journal,
}

impl Airplay2Route {
    pub(crate) fn open(&self, volume: &DeviceVolume) -> io::Result<Arc<Session>> {
        if !self.options.airplay2 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "AirPlay 2 n'est pas activé"));
        }
        let opened = airplay2_connection::open(&self.device, &self.options, &self.journal).and_then(|(connection, level)| Session::start(&self.device.as_device(), connection, level, volume));
        let error = match opened {
            Ok(session) => return Ok(session),
            Err(error) => error,
        };
        self.journal.failed(&error.to_string());
        // Un code à saisir ou un appareil occupé se dit à l'utilisateur, sans repli.
        match (&self.fallback, AirplayFailure::of_opening(&error)) {
            (Some(device), AirplayFailure::Refused | AirplayFailure::ClockRefused) => {
                self.journal.log("repli sur AirPlay 1");
                Session::open(device, volume)
            }
            _ => Err(error),
        }
    }
}
