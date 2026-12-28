//! Appareils annoncés par `_airplay._tcp`, et ce que disent leurs champs `features` et
//! `flags` (openairplay.github.io/airplay-spec).

use crate::output::airplay::airplay_device::{AirplayDevice, AirplayDisplay, AirplayEncryption};
use crate::output::airplay::airplay_mdns::MdnsService;
use std::net::Ipv4Addr;

pub(crate) const AIRPLAY_SERVICE: &str = "_airplay._tcp.local";

const FEATURE_AUDIO: u32 = 9;
const FEATURE_ARTWORK: u32 = 15;
const FEATURE_PROGRESS: u32 = 16;
const FEATURE_TEXT: u32 = 17;
const FEATURE_PTP: u32 = 41;
const FEATURE_HOMEKIT_PAIRING: u32 = 46;
const FEATURE_ENCRYPTED_PAIRING: u32 = 48;

const STATUS_PIN: u64 = 1 << 3;
const STATUS_PASSWORD: u64 = 1 << 7;
const STATUS_ONE_TIME_PAIRING: u64 = 1 << 9;

/// Appareil AirPlay 2 joignable.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Airplay2Device {
    /// Même identifiant que l'appareil AirPlay 1 du même nom : `airplay:<adresse MAC>@<nom>`.
    pub id: String,
    pub name: String,
    pub model: String,
    /// Version du récepteur AirPlay (`srcvers`), pour les diagnostics.
    pub version: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    /// Champ `features`.
    pub features: u64,
    /// Champ `flags` : réglages du moment.
    pub flags: u64,
}

/// Ce qu'il faut pour être admis par l'appareil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "snake_case"))]
pub enum Airplay2Access {
    /// Rien : association sans code à chaque connexion.
    Open,
    /// Un code affiché par l'appareil, demandé une seule fois.
    Code,
    /// Un mot de passe : non pris en charge.
    Password,
}

pub(crate) fn access(flags: u64) -> Airplay2Access {
    if flags & STATUS_PASSWORD != 0 {
        Airplay2Access::Password
    } else if flags & (STATUS_PIN | STATUS_ONE_TIME_PAIRING) != 0 {
        Airplay2Access::Code
    } else {
        Airplay2Access::Open
    }
}

impl Airplay2Device {
    /// Appareil connu par sa seule adresse ; ce qu'il sait faire est lu à la connexion.
    pub fn at(name: &str, ip: Ipv4Addr, port: u16) -> Self {
        Self { id: format!("airplay:{ip}@{name}"), name: name.to_string(), model: String::new(), version: String::new(), ip, port, features: 0, flags: 0 }
    }

    pub fn access(&self) -> Airplay2Access {
        access(self.flags)
    }

    /// L'appareil sait suivre une horloge PTP ; certains n'acceptent qu'elle, et refusent
    /// alors la nôtre (NTP).
    pub fn supports_ptp(&self) -> bool {
        self.has(FEATURE_PTP)
    }

    fn has(&self, feature: u32) -> bool {
        self.features >> feature & 1 == 1
    }

    pub(crate) fn from_service(service: &MdnsService) -> Result<Self, &'static str> {
        let ip = service.ip.ok_or("adresse inconnue")?;
        let mac: String = service.txt("deviceid").unwrap_or_default().chars().filter(char::is_ascii_hexdigit).collect::<String>().to_uppercase();
        let name = service.instance.clone();
        let mut device = Self {
            id: format!("airplay:{mac}@{name}"),
            name,
            model: service.txt("model").unwrap_or_default().to_string(),
            version: service.txt("srcvers").unwrap_or_default().to_string(),
            ip,
            port: service.port,
            features: service.txt("features").and_then(parse_features).ok_or("champ features illisible")?,
            flags: service.txt("flags").and_then(parse_hex).unwrap_or(0),
        };
        if service.txt("pw").is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1") {
            device.flags |= STATUS_PASSWORD;
        }
        if !device.has(FEATURE_AUDIO) {
            return Err("pas de son");
        }
        // Sans ces bits, l'appareil annonce `_airplay._tcp` mais ne parle qu'AirPlay 1.
        if !device.has(FEATURE_HOMEKIT_PAIRING) && !device.has(FEATURE_ENCRYPTED_PAIRING) {
            return Err("AirPlay 1 seulement");
        }
        Ok(device)
    }

    fn display(&self) -> AirplayDisplay {
        // Adresse saisie à la main : le texte seul est tenté.
        let known = self.features != 0;
        AirplayDisplay { text: !known || self.has(FEATURE_TEXT), artwork: self.has(FEATURE_ARTWORK), progress: self.has(FEATURE_PROGRESS) }
    }

    /// Le même appareil vu par le reste du moteur.
    pub(crate) fn as_device(&self) -> AirplayDevice {
        AirplayDevice { id: self.id.clone(), name: self.name.clone(), model: self.model.clone(), ip: self.ip, port: self.port, encryption: AirplayEncryption::None, display: self.display() }
    }
}

fn parse_hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
}

/// « 0x4A7FDFD5,0x3C177FDE » : mot bas puis mot haut ; un mot seul est accepté.
fn parse_features(text: &str) -> Option<u64> {
    let (low, high) = text.split_once(',').unwrap_or((text, "0"));
    let (low, high) = (parse_hex(low)?, parse_hex(high)?);
    (high <= u64::from(u32::MAX)).then_some(high << 32 | low & u64::from(u32::MAX))
}

#[cfg(test)]
#[path = "airplay2_device_tests.rs"]
mod tests;
