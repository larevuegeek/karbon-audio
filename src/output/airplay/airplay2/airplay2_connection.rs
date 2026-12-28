//! Ouverture d'une connexion AirPlay 2 : questions, association, session, flux. Le reste
//! (envoi cadencé, vidage, retransmissions) est commun avec AirPlay 1.

use super::airplay2_credentials::AirplayCredentials;
use super::airplay2_device::{Airplay2Access, Airplay2Device, access};
use super::airplay2_endpoint::AirplayOptions;
use super::airplay2_events::EventChannel;
use super::airplay2_pairing::{pair_transient, pair_verify, random_key, random_uuid};
use super::airplay2_plist::{Plist, dict};
use super::airplay2_report::{Airplay2Step, Journal};
use crate::output::airplay::airplay_alac::FRAMES_PER_PACKET;
use crate::output::airplay::airplay_failure::AirplayFailure;
use crate::output::airplay::airplay_rtsp::{Rtsp, RtspWorker};
use crate::output::airplay::airplay_session::{Channels, Connection, DECLARED_LATENCY, DEFAULT_DEVICE_LATENCY, SAMPLE_RATE};
use crate::output::airplay::airplay_volume::{level_of, volume_body};
use crate::util::crypto::chacha20_poly1305::{Key, counter_nonce, seal};
use crate::util::crypto::sha512::sha512;
use crate::util::system_random::random_u64;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

const PLIST: &str = "application/x-apple-binary-plist";
/// ALAC 16 bits 44,1 kHz stéréo dans `audioFormat`.
const ALAC_44100_16_2: u64 = 1 << 18;
/// Flux « temps réel » ; 103 serait le flux « buffered », sur TCP.
const REALTIME: u64 = 96;
/// En-tête RTP des paquets de son.
const HEADER: usize = 12;

/// Ce qu'AirPlay 2 ajoute à une connexion.
pub(crate) struct Airplay2Link {
    /// Clé du son, tirée au hasard pour chaque flux.
    key: Key,
    counter: u64,
    _events: Option<EventChannel>,
}

impl Airplay2Link {
    /// Les appareils Apple coupent une session sans signe de vie.
    pub(crate) const FEEDBACK: Duration = Duration::from_secs(2);
    /// Dictionnaire vide : toute la session est fermée, pas un seul flux.
    pub(crate) const TEARDOWN_BODY: (&'static str, &'static [u8]) = (PLIST, b"bplist00\xD0\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x09");

    /// Chiffre le son d'un paquet complet ; le numéro du chiffrement voyage à la fin.
    pub(crate) fn seal(&mut self, packet: &mut Vec<u8>) {
        let nonce = counter_nonce(self.counter);
        self.counter += 1;
        let (header, payload) = packet.split_at_mut(HEADER);
        let tag = seal(&self.key, &nonce, &header[4..], payload);
        packet.extend_from_slice(&tag);
        packet.extend_from_slice(&nonce[4..]);
    }
}

/// Ouvre la connexion ; rend aussi le volume actuel de l'appareil, s'il le donne.
pub(super) fn open(device: &Airplay2Device, options: &AirplayOptions, journal: &Journal) -> io::Result<(Connection, Option<f32>)> {
    let stats = journal.restart();
    let mut rtsp = Rtsp::connect_airplay2(SocketAddr::new(device.ip.into(), device.port))?;
    journal.log("connecté");
    let info = read_info(&mut rtsp, device, journal)?;

    journal.step(Airplay2Step::Pairing);
    let secret = match &options.credentials {
        Some(credentials) => pair_verify(&mut rtsp, credentials).inspect(|_| journal.log("association gardée reconnue par l'appareil"))?,
        None => {
            match info.access {
                Airplay2Access::Password => return Err(AirplayFailure::PasswordRequired.error("appareil protégé par un mot de passe, non pris en charge")),
                Airplay2Access::Code => return Err(AirplayFailure::PairingRequired.error("l'appareil demande une association avec un code")),
                Airplay2Access::Open => {}
            }
            pair_transient(&mut rtsp).inspect(|_| journal.log("association sans code acceptée"))?
        }
    };
    rtsp.encrypt(secret.control());

    journal.step(Airplay2Step::Setup);
    let channels = Channels::open(stats)?;
    let session = session_request(options, channels.timing_port)?;
    let answer = setup(&mut rtsp, &session).map_err(|error| match AirplayFailure::refused_status(&error) {
        // Rien d'autre que l'horloge n'est choisi à ce stade.
        Some(400 | 406 | 415 | 501) => {
            journal.step(Airplay2Step::Clock);
            AirplayFailure::ClockRefused.error(format!("{error} : l'appareil ne veut sans doute que l'horloge PTP"))
        }
        _ => error,
    })?;
    journal.log(format!("session acceptée (champs : {})", answer.keys()));
    // À ouvrir avant RECORD : des appareils l'attendent pour y répondre.
    let events = match answer.get("eventPort").and_then(Plist::as_port) {
        Some(port) => Some(EventChannel::open(SocketAddr::new(device.ip.into(), port), secret.events(), journal.clone())?),
        None => None,
    };
    journal.log(if events.is_some() { "canal des événements ouvert" } else { "pas de canal des événements" });
    let random = random_u64();
    let (sequence, head) = (random as u16, u64::from((random >> 16) as u32));
    rtsp.request("RECORD", None, &[("Range", "npt=0-".into()), ("RTP-Info", format!("seq={sequence};rtptime={}", head as u32))], None)?;
    journal.log("RECORD accepté");

    let key = random_key()?;
    let request = stream_request(&key, channels.control_port, rtsp.id());
    let answer = setup(&mut rtsp, &request).map_err(|error| match error.kind() {
        // L'appareil se tait tant que notre horloge ne lui a pas répondu.
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock if journal.report().clock_requests == 0 => {
            journal.step(Airplay2Step::Clock);
            AirplayFailure::ClockRefused.error("pas de réponse au SETUP du flux, et aucune question d'horloge reçue : pare-feu de cet ordinateur (UDP entrant), ou horloge PTP exigée")
        }
        _ => error,
    })?;
    let stream = answer.get("streams").and_then(|streams| streams.as_array().first());
    let port = |name: &str| stream.and_then(|stream| stream.get(name)).and_then(Plist::as_port);
    let (Some(data_port), Some(control_port)) = (port("dataPort"), port("controlPort")) else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("SETUP du flux : ports absents (champs : {})", stream.map(Plist::keys).unwrap_or_default())));
    };
    journal.log("flux ALAC 16 bits 44,1 kHz accepté");
    // Des appareils restent muets tant qu'ils n'ont pas reçu de volume : le leur, inchangé.
    if let Some(level) = info.volume
        && let Err(error) = rtsp.request("SET_PARAMETER", None, &[], Some(("text/parameters", volume_body(level).as_bytes())))
    {
        AirplayFailure::refused_status(&error).ok_or(error)?;
        journal.log("volume refusé");
    }

    let audio = UdpSocket::bind(("0.0.0.0", 0))?;
    audio.connect((device.ip, data_port))?;
    journal.step(Airplay2Step::Clock);
    let connection = Connection {
        rtsp: RtspWorker::spawn(rtsp)?,
        audio,
        control_address: SocketAddr::new(device.ip.into(), control_port),
        cipher: None,
        ssrc: (random >> 32) as u32,
        sequence,
        head,
        latency: DECLARED_LATENCY + DEFAULT_DEVICE_LATENCY,
        airplay2: Some(Airplay2Link { key, counter: 0, _events: events }),
        channels,
    };
    Ok((connection, info.volume))
}

struct Info {
    access: Airplay2Access,
    volume: Option<f32>,
}

/// `GET /info` : réglages du moment ; ceux de l'annonce Bonjour s'il ne répond pas à la question.
fn read_info(rtsp: &mut Rtsp, device: &Airplay2Device, journal: &Journal) -> io::Result<Info> {
    let body = match rtsp.request("GET", Some("/info"), &[], None) {
        Ok(response) => Plist::from_bytes(&response.body),
        Err(error) if AirplayFailure::refused_status(&error).is_some() => {
            journal.log(error.to_string());
            None
        }
        Err(error) => return Err(error),
    };
    let Some(info) = body else {
        journal.log("informations de l'appareil non lues : celles de l'annonce Bonjour sont gardées");
        return Ok(Info { access: device.access(), volume: None });
    };
    let int = |key: &str| info.get(key).and_then(Plist::as_int);
    let text = |key: &str| match info.get(key) {
        Some(Plist::Text(text)) => text.as_str(),
        _ => "?",
    };
    let flags = int("statusFlags").unwrap_or(device.flags);
    let volume = info.get("initialVolume").and_then(Plist::as_real).and_then(|decibels| level_of(decibels as f32));
    journal.log(format!(
        "appareil {}, version {}, système {}, features {:#x}, état {flags:#x}, volume {}",
        text("model"),
        text("sourceVersion"),
        text("osVersion"),
        int("features").unwrap_or(device.features),
        if volume.is_some() { "lu" } else { "non donné" },
    ));
    Ok(Info { access: access(flags), volume })
}

fn setup(rtsp: &mut Rtsp, body: &Plist) -> io::Result<Plist> {
    let response = rtsp.request("SETUP", None, &[], Some((PLIST, &body.to_bytes())))?;
    Plist::from_bytes(&response.body).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "SETUP : réponse illisible"))
}

fn session_request(options: &AirplayOptions, timing_port: u16) -> io::Result<Plist> {
    let id = sender_address(options.credentials.as_ref());
    Ok(dict([
        ("deviceID", id.as_str().into()),
        ("macAddress", id.as_str().into()),
        ("sessionUUID", random_uuid()?.as_str().into()),
        ("timingPort", Plist::Int(timing_port.into())),
        ("timingProtocol", "NTP".into()),
        ("isMultiSelectAirPlay", Plist::Bool(true)),
        ("groupContainsGroupLeader", Plist::Bool(false)),
        ("name", options.sender_name.as_str().into()),
    ]))
}

fn stream_request(key: &Key, control_port: u16, id: u32) -> Plist {
    let stream = dict([
        ("audioFormat", Plist::Int(ALAC_44100_16_2)),
        ("audioMode", "default".into()),
        ("controlPort", Plist::Int(control_port.into())),
        // Type de compression : ALAC.
        ("ct", Plist::Int(2)),
        ("isMedia", Plist::Bool(true)),
        ("latencyMax", Plist::Int(DECLARED_LATENCY + DEFAULT_DEVICE_LATENCY)),
        ("latencyMin", Plist::Int(DEFAULT_DEVICE_LATENCY)),
        ("shk", Plist::Data(key.to_vec())),
        ("spf", Plist::Int(FRAMES_PER_PACKET as u64)),
        ("sr", Plist::Int(SAMPLE_RATE.into())),
        ("type", Plist::Int(REALTIME)),
        ("supportsDynamicStreamID", Plist::Bool(false)),
        ("streamConnectionID", Plist::Int(id.into())),
    ]);
    dict([("streams", Plist::Array(vec![stream]))])
}

/// Adresse MAC inventée, la même tant que l'association dure ; la vraie n'est jamais donnée.
fn sender_address(credentials: Option<&AirplayCredentials>) -> String {
    let random = random_u64().to_be_bytes();
    let hash = sha512(&[credentials.map_or(&random[..], |credentials| credentials.sender_id.as_bytes())]);
    // Bit « administrée localement » : jamais celle d'une vraie carte.
    let bytes = [(hash[0] & 0xFC) | 0x02, hash[1], hash[2], hash[3], hash[4], hash[5]];
    bytes.map(|byte| format!("{byte:02X}")).join(":")
}

#[cfg(test)]
#[path = "airplay2_connection_tests.rs"]
mod tests;
