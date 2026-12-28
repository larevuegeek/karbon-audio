//! Appareils AirPlay des deux générations réunis : présent dans les deux annonces, un
//! appareil n'apparaît qu'une fois.

use super::airplay2_credentials::AirplayCredentials;
use super::airplay2_device::{AIRPLAY_SERVICE, Airplay2Device};
use crate::output::airplay::airplay_device::{AirplayDevice, discover_airplay_devices_on};
use crate::output::airplay::airplay_mdns::browse;
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

/// Réglages d'une sortie AirPlay. Par défaut : AirPlay 1 seulement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AirplayOptions {
    /// Cherche et essaie AirPlay 2 avant AirPlay 1. À l'essai : éteint par défaut.
    pub airplay2: bool,
    /// Clés rendues par [`AirplayPairing`](super::AirplayPairing), pour un appareil à code.
    pub credentials: Option<AirplayCredentials>,
    /// Nom de l'émetteur donné à l'appareil.
    pub sender_name: String,
}

impl Default for AirplayOptions {
    fn default() -> Self {
        Self { airplay2: false, credentials: None, sender_name: "karbon-audio".into() }
    }
}

/// Appareil joignable en AirPlay 1, en AirPlay 2, ou les deux.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct AirplayEndpoint {
    /// Celui de l'appareil AirPlay 1 : un choix déjà gardé par l'application reste bon.
    pub id: String,
    pub name: String,
    pub model: String,
    pub ip: Ipv4Addr,
    pub airplay1: Option<AirplayDevice>,
    pub airplay2: Option<Airplay2Device>,
}

impl From<AirplayDevice> for AirplayEndpoint {
    fn from(device: AirplayDevice) -> Self {
        Self { id: device.id.clone(), name: device.name.clone(), model: device.model.clone(), ip: device.ip, airplay1: Some(device), airplay2: None }
    }
}

impl From<Airplay2Device> for AirplayEndpoint {
    fn from(device: Airplay2Device) -> Self {
        Self { id: device.id.clone(), name: device.name.clone(), model: device.model.clone(), ip: device.ip, airplay1: None, airplay2: Some(device) }
    }
}

/// Appareils qui répondent pendant `wait`, triés par nom, sur les cartes données par leur
/// adresse (vide : celle de la route par défaut). Sans `options.airplay2`, ce sont ceux de
/// [`discover_airplay_devices_on`].
pub fn discover_airplay_endpoints(wait: Duration, interfaces: &[Ipv4Addr], options: &AirplayOptions) -> io::Result<Vec<AirplayEndpoint>> {
    if !options.airplay2 {
        return Ok(merge(discover_airplay_devices_on(wait, interfaces)?, Vec::new()));
    }
    let (first, second) = std::thread::scope(|scope| {
        let second = scope.spawn(|| browse(AIRPLAY_SERVICE, wait, interfaces));
        (discover_airplay_devices_on(wait, interfaces), second.join().unwrap_or_else(|_| Err(io::Error::other("recherche AirPlay 2 interrompue"))))
    });
    let second = second?.iter().filter_map(|service| Airplay2Device::from_service(service).ok()).collect();
    Ok(merge(first?, second))
}

/// Adresse MAC de l'identifiant `airplay:<adresse MAC>@<nom>`.
fn mac(id: &str) -> Option<String> {
    let (mac, _) = id.strip_prefix("airplay:")?.split_once('@')?;
    (!mac.is_empty()).then(|| mac.to_uppercase())
}

fn merge(first: Vec<AirplayDevice>, second: Vec<Airplay2Device>) -> Vec<AirplayEndpoint> {
    let mut endpoints: Vec<AirplayEndpoint> = first.into_iter().map(AirplayEndpoint::from).collect();
    for device in second {
        match endpoints.iter_mut().find(|endpoint| endpoint.id == device.id || mac(&endpoint.id).is_some_and(|address| Some(address) == mac(&device.id))) {
            // Le même vu par plusieurs cartes réseau : le premier est gardé.
            Some(endpoint) => endpoint.airplay2 = endpoint.airplay2.take().or(Some(device)),
            None => endpoints.push(device.into()),
        }
    }
    endpoints.sort_by_key(|endpoint| endpoint.name.to_lowercase());
    endpoints
}

#[cfg(test)]
#[path = "airplay2_endpoint_tests.rs"]
mod tests;
