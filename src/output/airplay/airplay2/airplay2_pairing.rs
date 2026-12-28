//! Association HomeKit : sans code (« transient »), avec le code affiché par l'appareil
//! (pair-setup, une fois), puis vérification des clés gardées (pair-verify, à chaque connexion).

use super::airplay2_channel::SharedSecret;
use super::airplay2_credentials::AirplayCredentials;
use super::airplay2_device::Airplay2Device;
use super::airplay2_tlv::{self as tlv, Tlv};
use crate::output::airplay::airplay_failure::AirplayFailure;
use crate::output::airplay::airplay_rtsp::Rtsp;
use crate::util::crypto::chacha20_poly1305::{Key, Nonce, TAG, open, seal};
use crate::util::crypto::srp::SrpClient;
use crate::util::crypto::{ed25519, x25519};
use crate::util::system_random::fill_random;
use std::io;
use std::net::SocketAddr;

const USER: &[u8] = b"Pair-Setup";
/// Code fixe de l'association sans code.
const TRANSIENT_CODE: &[u8] = b"3939";
/// Demande une association sans code, valable le temps de la connexion.
const TRANSIENT_FLAG: u8 = 0x10;
const ERROR_AUTHENTICATION: u8 = 2;
/// Valeurs de `X-Apple-HKP`.
const WITH_CODE: &str = "3";
const WITHOUT_CODE: &str = "4";

const SETUP_KEY: (&str, &str) = ("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info");
const SETUP_SIGN: (&str, &str) = ("Pair-Setup-Controller-Sign-Salt", "Pair-Setup-Controller-Sign-Info");
const VERIFY_KEY: (&str, &str) = ("Pair-Verify-Encrypt-Salt", "Pair-Verify-Encrypt-Info");

/// Association en cours : l'appareil affiche un code, à donner à [`finish`](Self::finish).
///
/// ```no_run
/// # use karbon_audio::output::airplay::{Airplay2Device, AirplayPairing};
/// # fn pair(device: &Airplay2Device, ask: impl Fn() -> String) -> std::io::Result<String> {
/// let pairing = AirplayPairing::start(device)?; // un code apparaît sur l'appareil
/// let credentials = pairing.finish(&ask(), "Mon application")?;
/// Ok(credentials.export()) // à garder par l'application, comme un mot de passe
/// # }
/// ```
pub struct AirplayPairing {
    rtsp: Rtsp,
    challenge: Challenge,
}

/// Sel et clé publique SRP de l'appareil.
struct Challenge {
    salt: Vec<u8>,
    key: Vec<u8>,
}

impl AirplayPairing {
    /// Fait afficher un code par l'appareil. Chaque appel en affiche un nouveau.
    pub fn start(device: &Airplay2Device) -> io::Result<Self> {
        let mut rtsp = Rtsp::connect_airplay2(SocketAddr::new(device.ip.into(), device.port))?;
        rtsp.request("POST", Some("/pair-pin-start"), &[("X-Apple-HKP", WITH_CODE.into())], Some(("application/octet-stream", &[])))?;
        let challenge = ask_challenge(&mut rtsp, false)?;
        Ok(Self { rtsp, challenge })
    }

    /// Termine l'association. `sender_name` : nom montré dans les réglages de l'appareil. Après
    /// un code faux ([`AirplayFailure::WrongCode`]), il faut repartir de `start`.
    pub fn finish(mut self, code: &str, sender_name: &str) -> io::Result<AirplayCredentials> {
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        if code.is_empty() {
            return Err(AirplayFailure::WrongCode.error("code vide"));
        }
        let secret = SharedSecret::new(&prove_code(&mut self.rtsp, &self.challenge, code.as_bytes(), false)?);

        let sender_id = random_uuid()?;
        let sender_key = random_key()?;
        let public = ed25519::public_key(&sender_key);
        let signed = [&secret.derive(SETUP_SIGN.0, SETUP_SIGN.1)[..], sender_id.as_bytes(), &public].concat();
        let identity = tlv::write(&[(tlv::IDENTIFIER, sender_id.as_bytes()), (tlv::PUBLIC_KEY, &public), (tlv::SIGNATURE, &ed25519::sign(&sender_key, &signed)), (tlv::NAME, &opack_name(sender_name))]);
        let key = secret.derive(SETUP_KEY.0, SETUP_KEY.1);
        let answer = exchange(&mut self.rtsp, "/pair-setup", false, &[(tlv::STATE, &[5]), (tlv::ENCRYPTED_DATA, &sealed(&key, b"PS-Msg05", &identity))])?;
        // Lisible par qui connaît le code seulement ; la clé reçue servira à chaque connexion.
        let device = unsealed(&key, b"PS-Msg06", answer.get(tlv::ENCRYPTED_DATA))?;
        let (Some(device_id), Some(device_key)) = (device.get(tlv::IDENTIFIER), device.array(tlv::PUBLIC_KEY)) else {
            return Err(unreadable("identité de l'appareil absente"));
        };
        Ok(AirplayCredentials { sender_id, sender_key, device_id: device_id.to_vec(), device_key })
    }
}

/// Association sans code ; rend le secret de la connexion.
pub(super) fn pair_transient(rtsp: &mut Rtsp) -> io::Result<SharedSecret> {
    let paired = ask_challenge(rtsp, true).and_then(|challenge| prove_code(rtsp, &challenge, TRANSIENT_CODE, true));
    paired.map(|secret| SharedSecret::new(&secret))
}

/// Ouvre la connexion avec les clés gardées ; rend le secret de la connexion.
pub(super) fn pair_verify(rtsp: &mut Rtsp, credentials: &AirplayCredentials) -> io::Result<SharedSecret> {
    let ephemeral = random_key()?;
    let public = x25519::public_key(&ephemeral);
    let answer = exchange(rtsp, "/pair-verify", false, &[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &public)]).map_err(forgotten)?;
    let device_public: [u8; 32] = answer.array(tlv::PUBLIC_KEY).ok_or_else(|| unreadable("clé de l'appareil absente"))?;
    let shared = x25519::shared_secret(&ephemeral, &device_public).ok_or_else(|| unreadable("clé de l'appareil invalide"))?;
    let secret = SharedSecret::new(&shared);
    let key = secret.derive(VERIFY_KEY.0, VERIFY_KEY.1);

    let device = unsealed(&key, b"PV-Msg02", answer.get(tlv::ENCRYPTED_DATA))?;
    let signature: [u8; 64] = device.array(tlv::SIGNATURE).ok_or_else(|| unreadable("signature de l'appareil absente"))?;
    let device_id = device.get(tlv::IDENTIFIER).unwrap_or_default();
    let signed = [&device_public[..], device_id, &public].concat();
    if device_id != credentials.device_id || !ed25519::verify(&credentials.device_key, &signed, &signature) {
        return Err(AirplayFailure::PairingRequired.error("ce n'est pas l'appareil associé, ou il a été réinitialisé : l'associer de nouveau"));
    }

    let signed = [&public[..], credentials.sender_id.as_bytes(), &device_public].concat();
    let identity = tlv::write(&[(tlv::IDENTIFIER, credentials.sender_id.as_bytes()), (tlv::SIGNATURE, &ed25519::sign(&credentials.sender_key, &signed))]);
    exchange(rtsp, "/pair-verify", false, &[(tlv::STATE, &[3]), (tlv::ENCRYPTED_DATA, &sealed(&key, b"PV-Msg03", &identity))]).map_err(forgotten)?;
    Ok(secret)
}

/// Premier échange : le sel et la clé publique de l'appareil.
fn ask_challenge(rtsp: &mut Rtsp, transient: bool) -> io::Result<Challenge> {
    let mut items: Vec<(u8, &[u8])> = vec![(tlv::METHOD, &[0]), (tlv::STATE, &[1])];
    if transient {
        items.push((tlv::FLAGS, &[TRANSIENT_FLAG]));
    }
    let answer = exchange(rtsp, "/pair-setup", transient, &items)?;
    match (answer.get(tlv::SALT), answer.get(tlv::PUBLIC_KEY)) {
        (Some(salt), Some(key)) => Ok(Challenge { salt: salt.to_vec(), key: key.to_vec() }),
        _ => Err(unreadable("défi absent")),
    }
}

/// Second échange : chacun prouve qu'il connaît le code. Rend la clé partagée.
fn prove_code(rtsp: &mut Rtsp, challenge: &Challenge, code: &[u8], transient: bool) -> io::Result<[u8; 64]> {
    let client = SrpClient::new(USER, code, &random_key()?, &challenge.salt, &challenge.key).ok_or_else(|| unreadable("défi invalide"))?;
    let answer = exchange(rtsp, "/pair-setup", transient, &[(tlv::STATE, &[3]), (tlv::PUBLIC_KEY, &client.public_key), (tlv::PROOF, &client.proof)])?;
    client.finish(answer.get(tlv::PROOF).unwrap_or_default()).ok_or_else(|| unreadable("preuve de l'appareil fausse"))
}

fn exchange(rtsp: &mut Rtsp, path: &str, transient: bool, items: &[(u8, &[u8])]) -> io::Result<Tlv> {
    let kind = if transient { WITHOUT_CODE } else { WITH_CODE };
    let response = rtsp.request("POST", Some(path), &[("X-Apple-HKP", kind.into())], Some(("application/octet-stream", &tlv::write(items)))).map_err(|error| match AirplayFailure::refused_status(&error) {
        // « Connection Authorization Required » : un code est exigé.
        Some(470) => AirplayFailure::PairingRequired.error("association sans code refusée (470) : l'appareil veut un code"),
        Some(403) => AirplayFailure::Refused.error("association interdite (403) : voir « Autoriser l'accès » dans les réglages AirPlay de l'appareil"),
        _ => error,
    })?;
    let answer = Tlv::parse(&response.body).ok_or_else(|| unreadable("champs mal formés"))?;
    match answer.error() {
        None => Ok(answer),
        Some(code) => Err(refusal(code, transient)),
    }
}

/// Erreur donnée par l'appareil dans sa réponse.
fn refusal(code: u8, transient: bool) -> io::Error {
    match code {
        ERROR_AUTHENTICATION if transient => AirplayFailure::PairingRequired.error("association sans code refusée : l'appareil veut un code"),
        ERROR_AUTHENTICATION => AirplayFailure::WrongCode.error("code refusé par l'appareil"),
        3 | 5 => AirplayFailure::Refused.error(format!("trop d'essais de code (erreur {code}) : attendre quelques minutes, ou redémarrer l'appareil")),
        4 => AirplayFailure::Refused.error("l'appareil a trop d'associations : en retirer dans ses réglages"),
        6 => AirplayFailure::Refused.error("l'appareil n'accepte pas d'association en ce moment"),
        7 => AirplayFailure::Busy.error("une autre association est en cours"),
        _ => AirplayFailure::Refused.error(format!("association refusée (erreur {code})")),
    }
}

/// Un refus des clés gardées veut dire que l'appareil a oublié l'association.
fn forgotten(error: io::Error) -> io::Error {
    match AirplayFailure::of_opening(&error) {
        AirplayFailure::WrongCode => AirplayFailure::PairingRequired.error("l'appareil a oublié l'association : l'associer de nouveau"),
        _ => error,
    }
}

fn unreadable(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("réponse d'association illisible : {what}"))
}

fn label_nonce(label: &[u8; 8]) -> Nonce {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(label);
    nonce
}

fn sealed(key: &Key, label: &[u8; 8], data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let tag = seal(key, &label_nonce(label), &[], &mut out);
    out.extend_from_slice(&tag);
    out
}

fn unsealed(key: &Key, label: &[u8; 8], data: Option<&[u8]>) -> io::Result<Tlv> {
    let mut data = data.unwrap_or_default().to_vec();
    let length = data.len().checked_sub(TAG).ok_or_else(|| unreadable("partie chiffrée absente"))?;
    let tag = data.split_off(length);
    if !open(key, &label_nonce(label), &[], &mut data, &tag) {
        return Err(unreadable("partie chiffrée altérée"));
    }
    Tlv::parse(&data).ok_or_else(|| unreadable("champs mal formés"))
}

/// Dictionnaire OPACK `{"name": <nom>}` ; un texte court tient en 32 octets.
fn opack_name(name: &str) -> Vec<u8> {
    let mut end = name.len().min(32);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    [&[0xE1, 0x44][..], b"name", &[0x40 + end as u8], &name.as_bytes()[..end]].concat()
}

pub(super) fn random_key() -> io::Result<[u8; 32]> {
    let mut key = [0; 32];
    fill_random(&mut key)?;
    Ok(key)
}

/// Identifiant aléatoire (UUID version 4, en capitales).
pub(super) fn random_uuid() -> io::Result<String> {
    let mut bytes = [0; 16];
    fill_random(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    Ok([&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-"))
}

#[cfg(test)]
#[path = "airplay2_pairing_tests.rs"]
mod tests;
