//! Clés d'association gardées par l'application : le moteur les rend une fois le code saisi,
//! et les reprend à chaque connexion.

use std::fmt;

const VERSION: &str = "airplay2-1";

/// Association avec un appareil. À garder comme un mot de passe : elle ouvre l'appareil sans
/// redemander le code. `Debug` ne la montre pas.
#[derive(Clone, PartialEq, Eq)]
pub struct AirplayCredentials {
    /// Notre identifiant, choisi à l'association.
    pub(crate) sender_id: String,
    /// Graine Ed25519 de notre clé.
    pub(crate) sender_key: [u8; 32],
    pub(crate) device_id: Vec<u8>,
    /// Clé publique de l'appareil.
    pub(crate) device_key: [u8; 32],
}

impl AirplayCredentials {
    /// Texte à garder par l'application (fichier protégé ou base).
    pub fn export(&self) -> String {
        format!("{VERSION}:{}:{}:{}:{}", hex(self.sender_id.as_bytes()), hex(&self.sender_key), hex(&self.device_id), hex(&self.device_key))
    }

    /// Relit un texte rendu par [`export`](Self::export) ; `None` s'il est abîmé.
    pub fn import(text: &str) -> Option<Self> {
        let mut parts = text.trim().split(':');
        if parts.next()? != VERSION {
            return None;
        }
        let mut next = || unhex(parts.next()?);
        let (sender_id, sender_key, device_id, device_key) = (next()?, next()?, next()?, next()?);
        if parts.next().is_some() || sender_id.is_empty() || device_id.is_empty() {
            return None;
        }
        Some(Self { sender_id: String::from_utf8(sender_id).ok()?, sender_key: sender_key.try_into().ok()?, device_id, device_key: device_key.try_into().ok()? })
    }
}

impl fmt::Debug for AirplayCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AirplayCredentials(masquées)")
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u32> = text.chars().map(|digit| digit.to_digit(16)).collect::<Option<_>>()?;
    let (pairs, rest) = digits.as_chunks::<2>();
    rest.is_empty().then(|| pairs.iter().map(|[high, low]| (high * 16 + low) as u8).collect())
}

#[cfg(test)]
#[path = "airplay2_credentials_tests.rs"]
mod tests;
