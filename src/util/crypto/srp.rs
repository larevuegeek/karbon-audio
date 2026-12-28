//! SRP-6a (RFC 5054) tel que HomeKit l'emploie : groupe de 3072 bits, SHA-512, utilisateur
//! « Pair-Setup », code affiché (ou fixe) comme mot de passe.

use super::constant_time::equal;
use super::sha512::sha512;
use super::srp_group::{BYTES, GENERATOR, Residue, prime_bytes};

pub(crate) type Proof = [u8; 64];

/// Côté émetteur, une fois la clé publique de l'appareil reçue.
pub(crate) struct SrpClient {
    pub(crate) public_key: [u8; BYTES],
    /// Preuve à envoyer : elle montre que le code est connu sans le donner.
    pub(crate) proof: Proof,
    /// Clé partagée si l'appareil connaît le même code.
    session_key: [u8; 64],
}

impl SrpClient {
    /// `ephemeral` : secret aléatoire à usage unique. `None` si la clé reçue est hors du groupe.
    pub(crate) fn new(user: &[u8], password: &[u8], ephemeral: &[u8; 32], salt: &[u8], server_key: &[u8]) -> Option<Self> {
        let server = Residue::from_be_bytes(server_key).filter(|key| !key.is_zero())?;
        let generator = Residue::small(GENERATOR);
        let public_key = generator.power(ephemeral).to_be_bytes();
        let server_key = server.to_be_bytes();
        let scrambler = sha512(&[&public_key, &server_key]);
        let private = private_key(user, password, salt);
        // S = (B − k·g^x)^(a + u·x), l'exposant réparti sur trois puissances.
        let base = server.sub(&multiplier().mul(&generator.power(&private)));
        let shared = base.power(ephemeral).mul(&base.power(&private).power(&scrambler));
        let session_key = session_key(&shared);
        let proof = client_proof(user, salt, &public_key, &server_key, &session_key);
        Some(Self { public_key, proof, session_key })
    }

    /// Clé partagée, si la preuve de l'appareil est la bonne.
    pub(crate) fn finish(self, server_proof: &[u8]) -> Option<[u8; 64]> {
        equal(&self.expected_server_proof(), server_proof).then_some(self.session_key)
    }

    fn expected_server_proof(&self) -> Proof {
        sha512(&[&self.public_key, &self.proof, &self.session_key])
    }
}

fn private_key(user: &[u8], password: &[u8], salt: &[u8]) -> Proof {
    sha512(&[salt, &sha512(&[user, b":", password])])
}

/// k = H(N | g), g complété à la taille du groupe.
fn multiplier() -> Residue {
    let mut generator = [0u8; BYTES];
    generator[BYTES - 1] = GENERATOR;
    let hash = sha512(&[&prime_bytes(), &generator]);
    // 512 bits : toujours sous le nombre premier.
    Residue::from_be_bytes(&hash).unwrap_or_else(|| Residue::small(0))
}

/// K = H(S) sans ses zéros de tête, comme le HomeKit ADK.
fn session_key(shared: &Residue) -> [u8; 64] {
    sha512(&[without_leading_zeros(&shared.to_be_bytes())])
}

fn without_leading_zeros(bytes: &[u8]) -> &[u8] {
    &bytes[bytes.iter().position(|&byte| byte != 0).unwrap_or(bytes.len())..]
}

/// M1 = H(H(N) xor H(g) | H(utilisateur) | sel | A | B | K).
fn client_proof(user: &[u8], salt: &[u8], client_key: &[u8; BYTES], server_key: &[u8; BYTES], session_key: &[u8; 64]) -> Proof {
    let mut group = sha512(&[&prime_bytes()]);
    group.iter_mut().zip(sha512(&[&[GENERATOR]])).for_each(|(byte, other)| *byte ^= other);
    sha512(&[&group, &sha512(&[user]), salt, without_leading_zeros(client_key), without_leading_zeros(server_key), session_key])
}

#[cfg(test)]
#[path = "srp_tests.rs"]
pub(crate) mod tests;
