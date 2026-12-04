//! Appareils AirPlay annoncés par Bonjour (`_raop._tcp`), et ce qu'ils acceptent.

use super::airplay_mdns::{MdnsService, browse};
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

const RAOP_SERVICE: &str = "_raop._tcp.local";

/// Chiffrement du flux audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AirplayEncryption {
    None,
    /// AES-128, clé chiffrée par la clé publique RSA des AirPort.
    Rsa,
}

/// Ce que l'appareil sait afficher (champ `md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AirplayDisplay {
    /// Titre, artiste, album.
    pub text: bool,
    pub artwork: bool,
    pub progress: bool,
}

impl AirplayDisplay {
    /// `md=0,1,2` ; absent, le texte seul est tenté.
    fn parse(md: Option<&str>) -> Self {
        let Some(md) = md else { return Self { text: true, ..Self::default() } };
        let has = |value: &str| md.split(',').any(|item| item.trim() == value);
        Self { text: has("0"), artwork: has("1"), progress: has("2") }
    }
}

/// Appareil AirPlay joignable.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AirplayDevice {
    /// `airplay:<instance>` : l'instance commence par l'adresse MAC, stable.
    pub id: String,
    pub name: String,
    pub model: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub encryption: AirplayEncryption,
    pub display: AirplayDisplay,
}

/// Appareils AirPlay qui répondent pendant `wait`, triés par nom, cherchés par la carte
/// réseau de la route par défaut.
pub fn discover_airplay_devices(wait: Duration) -> io::Result<Vec<AirplayDevice>> {
    discover_airplay_devices_on(wait, &[])
}

/// Comme `discover_airplay_devices`, sur chacune des cartes données par leur adresse
/// (vide : celle de la route par défaut).
pub fn discover_airplay_devices_on(wait: Duration, interfaces: &[Ipv4Addr]) -> io::Result<Vec<AirplayDevice>> {
    let mut found: Vec<AirplayDevice> = browse(RAOP_SERVICE, wait, interfaces)?.iter().filter_map(|service| from_service(service).ok()).collect();
    found.sort_by_key(|device| device.name.to_lowercase());
    found.dedup_by(|a, b| a.id == b.id);
    Ok(found)
}

/// Retient l'appareil s'il parle notre AirPlay : UDP, ALAC, sans mot de passe.
fn from_service(service: &MdnsService) -> Result<AirplayDevice, &'static str> {
    let ip = service.ip.ok_or("adresse inconnue")?;
    if service.txt("pw").is_some_and(|value| value.eq_ignore_ascii_case("true")) {
        return Err("protégé par mot de passe");
    }
    let has = |key: &str, value: &str| service.txt(key).is_none_or(|list| list.split(',').any(|item| item.trim() == value));
    if !has("tp", "UDP") {
        return Err("transport UDP absent");
    }
    if !has("cn", "1") {
        return Err("ALAC non accepté");
    }
    // Sans chiffrement si possible : accepté par la plupart des appareils.
    let encryption = if has("et", "0") {
        AirplayEncryption::None
    } else if has("et", "1") {
        AirplayEncryption::Rsa
    } else {
        return Err("chiffrement non pris en charge");
    };
    // « 0011223344@Salon » : le nom suit l'adresse MAC.
    let name = service.instance.split_once('@').map_or(service.instance.as_str(), |(_, name)| name).to_string();
    Ok(AirplayDevice {
        id: format!("airplay:{}", service.instance),
        name,
        model: service.txt("am").unwrap_or_default().to_string(),
        ip,
        port: service.port,
        encryption,
        display: AirplayDisplay::parse(service.txt("md")),
    })
}

#[cfg(test)]
#[path = "airplay_device_tests.rs"]
mod tests;
