//! Canaux chiffrés d'AirPlay 2 (RTSP et événements) : blocs de 1024 octets au plus, chacun
//! précédé de sa longueur et suivi de son étiquette, numérotés dans chaque sens.

use crate::util::crypto::chacha20_poly1305::{Key, TAG, counter_nonce, open, seal};
use crate::util::crypto::sha512::hkdf_sha512;
use std::io;

const BLOCK: usize = 1024;

/// Secret né de l'association, d'où viennent les clés de chaque canal.
pub(crate) struct SharedSecret(Vec<u8>);

impl SharedSecret {
    pub(crate) fn new(secret: &[u8]) -> Self {
        Self(secret.to_vec())
    }

    pub(crate) fn derive(&self, salt: &str, info: &str) -> Key {
        hkdf_sha512(&self.0, salt.as_bytes(), info.as_bytes())
    }

    /// Canal RTSP, vu de l'émetteur.
    pub(crate) fn control(&self) -> (Sealer, Opener) {
        (Sealer::new(self.derive("Control-Salt", "Control-Write-Encryption-Key")), Opener::new(self.derive("Control-Salt", "Control-Read-Encryption-Key")))
    }

    /// Canal des événements : l'appareil y tient le rôle du client, les clés sont donc croisées.
    pub(crate) fn events(&self) -> (Sealer, Opener) {
        (Sealer::new(self.derive("Events-Salt", "Events-Read-Encryption-Key")), Opener::new(self.derive("Events-Salt", "Events-Write-Encryption-Key")))
    }
}

pub(crate) struct Sealer {
    key: Key,
    counter: u64,
}

impl Sealer {
    pub(crate) fn new(key: Key) -> Self {
        Self { key, counter: 0 }
    }

    pub(crate) fn seal(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + data.len().div_ceil(BLOCK) * (2 + TAG));
        for chunk in data.chunks(BLOCK) {
            let length = (chunk.len() as u16).to_le_bytes();
            let mut block = chunk.to_vec();
            let tag = seal(&self.key, &counter_nonce(self.counter), &length, &mut block);
            self.counter += 1;
            out.extend_from_slice(&length);
            out.extend_from_slice(&block);
            out.extend_from_slice(&tag);
        }
        out
    }
}

pub(crate) struct Opener {
    key: Key,
    counter: u64,
}

impl Opener {
    pub(crate) fn new(key: Key) -> Self {
        Self { key, counter: 0 }
    }

    /// Déchiffre les blocs entiers de `pending` (retirés) à la suite de `clear`.
    pub(crate) fn open(&mut self, pending: &mut Vec<u8>, clear: &mut Vec<u8>) -> io::Result<()> {
        let mut done = 0;
        while let Some(length) = pending.get(done..done + 2).map(|bytes| [bytes[0], bytes[1]]) {
            let size = usize::from(u16::from_le_bytes(length));
            let Some(block) = pending.get_mut(done + 2..done + 2 + size + TAG) else { break };
            let (data, tag) = block.split_at_mut(size);
            if !open(&self.key, &counter_nonce(self.counter), &length, data, tag) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bloc chiffré illisible"));
            }
            self.counter += 1;
            clear.extend_from_slice(data);
            done += 2 + size + TAG;
        }
        pending.drain(..done);
        Ok(())
    }
}

#[cfg(test)]
#[path = "airplay2_channel_tests.rs"]
mod tests;
