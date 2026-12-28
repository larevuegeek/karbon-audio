//! Faux récepteur AirPlay 2 des essais : association, RTSP chiffré, horloge, son déchiffré.

use super::airplay2_channel::{Opener, Sealer, SharedSecret};
use super::airplay2_device::{Airplay2Access, Airplay2Device};
use super::airplay2_plist::{Plist, dict};
use super::airplay2_tlv::{self as tlv, Tlv};
use crate::output::airplay::airplay_alac::tests::decode_stereo;
use crate::util::crypto::chacha20_poly1305::{Key, Nonce, open, seal};
use crate::util::crypto::srp::tests::SrpServer;
use crate::util::crypto::{ed25519, x25519};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEVICE_ID: &[u8] = b"faux-recepteur";
const DEVICE_SEED: [u8; 32] = [0x5A; 32];
pub(crate) const CODE: &str = "0427";

#[derive(Clone)]
pub(crate) struct Behaviour {
    /// Ce que dit `statusFlags`.
    pub(crate) access: Airplay2Access,
    /// Refuse l'association sans code par un statut 470.
    pub(crate) refuses_transient: bool,
    /// Répond 400 à une session sur l'horloge NTP, comme Shairport Sync.
    pub(crate) ptp_only: bool,
    /// Ses questions d'horloge n'arrivent pas : il ne répond plus au SETUP du flux.
    pub(crate) clock_blocked: bool,
    /// Rang du paquet de son à perdre, puis à réclamer.
    pub(crate) loses: Option<usize>,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self { access: Airplay2Access::Open, refuses_transient: false, ptp_only: false, clock_blocked: false, loses: None }
    }
}

pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) uri: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) encrypted: bool,
}

impl Request {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

#[derive(Clone)]
pub(crate) struct Packet {
    pub(crate) sequence: u16,
    pub(crate) timestamp: u32,
    pub(crate) marker: bool,
    pub(crate) resent: bool,
    pub(crate) samples: Vec<i16>,
}

/// Ce que le récepteur a vu passer.
#[derive(Default)]
pub(crate) struct Seen {
    pub(crate) requests: Mutex<Vec<Request>>,
    pub(crate) packets: Mutex<Vec<Packet>>,
    /// Émetteurs associés : identifiant, clé publique.
    pub(crate) paired: Mutex<Vec<(Vec<u8>, [u8; 32])>>,
    pub(crate) sender_name: Mutex<Vec<u8>>,
    pub(crate) event_answer: Mutex<String>,
    pub(crate) clock_answers: Mutex<usize>,
    pub(crate) syncs: Mutex<usize>,
    /// Paquets illisibles avec la clé du flux.
    pub(crate) garbled: Mutex<usize>,
    events_open: AtomicBool,
    stop: AtomicBool,
}

pub(crate) struct FakeReceiver {
    pub(crate) device: Airplay2Device,
    pub(crate) seen: Arc<Seen>,
}

impl Drop for FakeReceiver {
    fn drop(&mut self) {
        self.seen.stop.store(true, Ordering::Release);
    }
}

impl FakeReceiver {
    pub(crate) fn start(behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut device = Airplay2Device::at("Récepteur d'essai", Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        device.features = 0x0001_C340_445F_8A00;
        let seen = Arc::new(Seen::default());
        let shared = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (behaviour, seen) = (behaviour.clone(), Arc::clone(&shared));
                std::thread::spawn(move || Visit::new(stream.unwrap(), behaviour, seen).serve());
            }
        });
        Self { device, seen }
    }

    /// Requêtes reçues, avec l'adresse quand elle dit quelque chose.
    pub(crate) fn methods(&self) -> Vec<String> {
        let name = |request: &Request| if request.uri.starts_with('/') { format!("{} {}", request.method, request.uri) } else { request.method.clone() };
        self.seen.requests.lock().unwrap().iter().map(name).collect()
    }

    pub(crate) fn count(&self, method: &str) -> usize {
        self.methods().iter().filter(|name| *name == method).count()
    }

    pub(crate) fn packet_count(&self) -> usize {
        self.seen.packets.lock().unwrap().len()
    }
}

fn nonce(label: &[u8; 8]) -> Nonce {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(label);
    nonce
}

fn sealed(key: &Key, label: &[u8; 8], items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut data = tlv::write(items);
    let tag = seal(key, &nonce(label), &[], &mut data);
    [&data[..], &tag].concat()
}

fn unsealed(key: &Key, label: &[u8; 8], data: &[u8]) -> Tlv {
    let (data, tag) = data.split_at(data.len() - 16);
    let mut data = data.to_vec();
    assert!(open(key, &nonce(label), &[], &mut data, tag), "partie chiffrée illisible");
    Tlv::parse(&data).unwrap()
}

/// Une connexion d'émetteur.
struct Visit {
    stream: TcpStream,
    behaviour: Behaviour,
    seen: Arc<Seen>,
    crypto: Option<(Sealer, Opener)>,
    pending: Vec<u8>,
    clear: Vec<u8>,
    srp: Option<SrpServer>,
    transient: bool,
    /// Secret de l'association finie : chiffre tout dès la réponse partie.
    secret: Option<SharedSecret>,
    /// Secret d'une association avec code pas encore finie.
    pairing: Option<SharedSecret>,
    /// pair-verify en cours : secret partagé, notre clé, celle de l'émetteur.
    verify: Option<([u8; 32], [u8; 32], [u8; 32])>,
}

impl Visit {
    fn new(stream: TcpStream, behaviour: Behaviour, seen: Arc<Seen>) -> Self {
        Self { stream, behaviour, seen, crypto: None, pending: Vec::new(), clear: Vec::new(), srp: None, transient: false, secret: None, pairing: None, verify: None }
    }

    fn serve(mut self) {
        while let Some(request) = self.read_request() {
            let sequence = request.header("CSeq").unwrap().to_string();
            let (status, body) = self.answer(&request);
            self.seen.requests.lock().unwrap().push(request);
            let mut out = format!("RTSP/1.0 {status}\r\nCSeq: {sequence}\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
            out.extend(body);
            if let Some((sealer, _)) = &mut self.crypto {
                out = sealer.seal(&out);
            }
            if self.stream.write_all(&out).is_err() {
                return;
            }
            if let (None, Some(secret)) = (&self.crypto, &self.secret) {
                self.crypto = Some((Sealer::new(secret.derive("Control-Salt", "Control-Read-Encryption-Key")), Opener::new(secret.derive("Control-Salt", "Control-Write-Encryption-Key"))));
            }
        }
    }

    fn read_request(&mut self) -> Option<Request> {
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(head) = self.clear.windows(4).position(|window| window == b"\r\n\r\n") {
                let text = String::from_utf8(self.clear[..head].to_vec()).unwrap();
                let mut lines = text.lines();
                let mut first = lines.next().unwrap().split(' ');
                let headers: Vec<(String, String)> = lines.map(|line| line.split_once(": ").unwrap()).map(|(key, value)| (key.to_string(), value.to_string())).collect();
                let mut request = Request { method: first.next().unwrap().into(), uri: first.next().unwrap().into(), headers, body: Vec::new(), encrypted: self.crypto.is_some() };
                let end = head + 4 + request.header("Content-Length").map_or(0, |value| value.parse::<usize>().unwrap());
                if self.clear.len() >= end {
                    request.body = self.clear[head + 4..end].to_vec();
                    self.clear.drain(..end);
                    return Some(request);
                }
            }
            let count = self.stream.read(&mut chunk).ok().filter(|&count| count > 0)?;
            match &mut self.crypto {
                None => self.clear.extend_from_slice(&chunk[..count]),
                Some((_, opener)) => {
                    self.pending.extend_from_slice(&chunk[..count]);
                    opener.open(&mut self.pending, &mut self.clear).unwrap();
                }
            }
        }
    }

    fn answer(&mut self, request: &Request) -> (&'static str, Vec<u8>) {
        const OK: &str = "200 OK";
        match (request.method.as_str(), request.uri.as_str()) {
            ("GET", "/info") => {
                assert_eq!(request.header("User-Agent"), Some("AirPlay/999.0.0"));
                let flags = match self.behaviour.access {
                    Airplay2Access::Open => 0x4,
                    Airplay2Access::Code => 0x644,
                    Airplay2Access::Password => 0x84,
                };
                (OK, dict([("statusFlags", Plist::Int(flags)), ("model", "Essai1,1".into()), ("initialVolume", Plist::Real(-15.0))]).to_bytes())
            }
            ("POST", "/pair-pin-start") => (OK, Vec::new()),
            ("POST", "/pair-setup") if self.behaviour.refuses_transient && request.header("X-Apple-HKP") == Some("4") => ("470 Connection Authorization Required", Vec::new()),
            ("POST", "/pair-setup") => (OK, self.pair_setup(&Tlv::parse(&request.body).unwrap())),
            ("POST", "/pair-verify") => (OK, self.pair_verify(&Tlv::parse(&request.body).unwrap())),
            _ if self.crypto.is_none() => ("403 Forbidden", Vec::new()),
            ("SETUP", _) => self.setup(&Plist::from_bytes(&request.body).unwrap()),
            // Comme un appareil Apple : pas de RECORD sans le canal des événements.
            ("RECORD", _) if !crate::output::airplay::airplay_session::tests::wait_for(Duration::from_secs(2), || self.seen.events_open.load(Ordering::Acquire)) => ("500 Internal Server Error", Vec::new()),
            _ => (OK, Vec::new()),
        }
    }

    fn pair_setup(&mut self, items: &Tlv) -> Vec<u8> {
        let refused = |state: u8| tlv::write(&[(tlv::STATE, &[state]), (tlv::ERROR, &[2])]);
        match items.get(tlv::STATE).unwrap() {
            [1] => {
                assert_eq!(items.get(tlv::METHOD), Some(&[0][..]));
                self.transient = items.get(tlv::FLAGS) == Some(&[0x10][..]);
                if self.transient && self.behaviour.access != Airplay2Access::Open {
                    return refused(2);
                }
                let salt = [0x33; 16];
                let server = SrpServer::new(b"Pair-Setup", if self.transient { b"3939" } else { CODE.as_bytes() }, &salt, &[0x77; 32]);
                let answer = tlv::write(&[(tlv::STATE, &[2]), (tlv::SALT, &salt), (tlv::PUBLIC_KEY, &server.public_key)]);
                self.srp = Some(server);
                answer
            }
            [3] => {
                let Some((proof, key)) = self.srp.take().unwrap().finish(items.get(tlv::PUBLIC_KEY).unwrap(), items.get(tlv::PROOF).unwrap()) else { return refused(4) };
                let secret = SharedSecret::new(&key);
                // Avec un code, la connexion ne sert qu'à l'association : rien n'est chiffré ensuite.
                *(if self.transient { &mut self.secret } else { &mut self.pairing }) = Some(secret);
                tlv::write(&[(tlv::STATE, &[4]), (tlv::PROOF, &proof)])
            }
            [5] => {
                let secret = self.pairing.take().unwrap();
                let key = secret.derive("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info");
                let sender = unsealed(&key, b"PS-Msg05", items.get(tlv::ENCRYPTED_DATA).unwrap());
                let (id, public) = (sender.get(tlv::IDENTIFIER).unwrap(), sender.array::<32>(tlv::PUBLIC_KEY).unwrap());
                let signed = [&secret.derive("Pair-Setup-Controller-Sign-Salt", "Pair-Setup-Controller-Sign-Info")[..], id, &public].concat();
                assert!(ed25519::verify(&public, &signed, &sender.array(tlv::SIGNATURE).unwrap()));
                *self.seen.sender_name.lock().unwrap() = sender.get(tlv::NAME).unwrap().to_vec();
                self.seen.paired.lock().unwrap().push((id.to_vec(), public));
                let device_key = ed25519::public_key(&DEVICE_SEED);
                let signed = [&secret.derive("Pair-Setup-Accessory-Sign-Salt", "Pair-Setup-Accessory-Sign-Info")[..], DEVICE_ID, &device_key].concat();
                let identity = sealed(&key, b"PS-Msg06", &[(tlv::IDENTIFIER, DEVICE_ID), (tlv::PUBLIC_KEY, &device_key), (tlv::SIGNATURE, &ed25519::sign(&DEVICE_SEED, &signed))]);
                tlv::write(&[(tlv::STATE, &[6]), (tlv::ENCRYPTED_DATA, &identity)])
            }
            state => panic!("état {state:?}"),
        }
    }

    fn pair_verify(&mut self, items: &Tlv) -> Vec<u8> {
        match items.get(tlv::STATE).unwrap() {
            [1] => {
                let sender: [u8; 32] = items.array(tlv::PUBLIC_KEY).unwrap();
                let ephemeral = [0x21; 32];
                let public = x25519::public_key(&ephemeral);
                let shared = x25519::shared_secret(&ephemeral, &sender).unwrap();
                let key = SharedSecret::new(&shared).derive("Pair-Verify-Encrypt-Salt", "Pair-Verify-Encrypt-Info");
                let signature = ed25519::sign(&DEVICE_SEED, &[&public[..], DEVICE_ID, &sender].concat());
                self.verify = Some((shared, public, sender));
                tlv::write(&[(tlv::STATE, &[2]), (tlv::PUBLIC_KEY, &public), (tlv::ENCRYPTED_DATA, &sealed(&key, b"PV-Msg02", &[(tlv::IDENTIFIER, DEVICE_ID), (tlv::SIGNATURE, &signature)]))])
            }
            [3] => {
                let (shared, public, sender) = self.verify.take().unwrap();
                let secret = SharedSecret::new(&shared);
                let proof = unsealed(&secret.derive("Pair-Verify-Encrypt-Salt", "Pair-Verify-Encrypt-Info"), b"PV-Msg03", items.get(tlv::ENCRYPTED_DATA).unwrap());
                let id = proof.get(tlv::IDENTIFIER).unwrap();
                let signed = [&sender[..], id, &public].concat();
                let known = self.seen.paired.lock().unwrap().iter().any(|(paired, key)| paired == id && ed25519::verify(key, &signed, &proof.array(tlv::SIGNATURE).unwrap()));
                if !known {
                    return tlv::write(&[(tlv::STATE, &[4]), (tlv::ERROR, &[2])]);
                }
                self.secret = Some(secret);
                tlv::write(&[(tlv::STATE, &[4])])
            }
            state => panic!("état {state:?}"),
        }
    }

    fn setup(&self, body: &Plist) -> (&'static str, Vec<u8>) {
        let Some(streams) = body.get("streams") else {
            assert_eq!(body.get("timingProtocol"), Some(&"NTP".into()));
            if self.behaviour.ptp_only {
                return ("400 Bad Request", Vec::new());
            }
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let secret = self.secret.as_ref().unwrap();
            let keys = (Sealer::new(secret.derive("Events-Salt", "Events-Write-Encryption-Key")), Opener::new(secret.derive("Events-Salt", "Events-Read-Encryption-Key")));
            let seen = Arc::clone(&self.seen);
            std::thread::spawn(move || send_event(&listener, keys, &seen));
            let (seen, timing) = (Arc::clone(&self.seen), body.get("timingPort").and_then(Plist::as_port).unwrap());
            if !self.behaviour.clock_blocked {
                std::thread::spawn(move || ask_clock(timing, &seen));
            }
            return ("200 OK", dict([("eventPort", Plist::Int(port.into())), ("timingPort", Plist::Int(0))]).to_bytes());
        };
        if self.behaviour.clock_blocked {
            std::thread::sleep(Duration::from_secs(20));
        }
        let stream = &streams.as_array()[0];
        for (name, value) in [("audioFormat", 0x40000), ("ct", 2), ("type", 96), ("sr", 44_100), ("spf", 352)] {
            assert_eq!(stream.get(name).and_then(Plist::as_int), Some(value), "{name}");
        }
        let Some(Plist::Data(key)) = stream.get("shk") else { panic!("clé du flux absente") };
        let ears = Ears { key: key[..].try_into().unwrap(), sender_control: stream.get("controlPort").and_then(Plist::as_port).unwrap(), loses: self.behaviour.loses, seen: Arc::clone(&self.seen) };
        let (data_port, control_port) = ears.listen();
        let stream = dict([("type", Plist::Int(96)), ("dataPort", Plist::Int(data_port.into())), ("controlPort", Plist::Int(control_port.into()))]);
        ("200 OK", dict([("streams", Plist::Array(vec![stream]))]).to_bytes())
    }
}

/// Envoie une commande sur le canal des événements et garde la réponse.
fn send_event(listener: &TcpListener, (mut sealer, mut opener): (Sealer, Opener), seen: &Seen) {
    let (mut stream, _) = listener.accept().unwrap();
    seen.events_open.store(true, Ordering::Release);
    let body = dict([("type", "updateInfo".into())]).to_bytes();
    let head = format!("POST /command RTSP/1.0\r\nCSeq: 12\r\nContent-Length: {}\r\n\r\n", body.len());
    stream.write_all(&sealer.seal(&[head.as_bytes(), &body].concat())).unwrap();
    let (mut pending, mut clear, mut chunk) = (Vec::new(), Vec::new(), [0u8; 1024]);
    while let Ok(count @ 1..) = stream.read(&mut chunk) {
        pending.extend_from_slice(&chunk[..count]);
        opener.open(&mut pending, &mut clear).unwrap();
        *seen.event_answer.lock().unwrap() = String::from_utf8(clear.clone()).unwrap();
    }
}

fn ask_clock(port: u16, seen: &Seen) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut question = [0u8; 32];
    question[..4].copy_from_slice(&[0x80, 0xD2, 0, 7]);
    question[24..].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    socket.send_to(&question, ("127.0.0.1", port)).unwrap();
    let mut answer = [0u8; 64];
    let count = socket.recv(&mut answer).unwrap();
    assert_eq!((count, answer[1], &answer[8..16]), (32, 0xD3, &question[24..]));
    *seen.clock_answers.lock().unwrap() += 1;
}

/// Réception du son.
struct Ears {
    key: Key,
    sender_control: u16,
    loses: Option<usize>,
    seen: Arc<Seen>,
}

impl Ears {
    fn listen(self) -> (u16, u16) {
        let bind = || {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
            socket
        };
        let (data, control) = (bind(), bind());
        // Sans attente ici : le son arrivé entre-temps déborderait du tampon.
        control.set_nonblocking(true).unwrap();
        let ports = (data.local_addr().unwrap().port(), control.local_addr().unwrap().port());
        std::thread::spawn(move || {
            let mut buffer = [0u8; 2048];
            let mut rank = 0;
            while !self.seen.stop.load(Ordering::Acquire) {
                if let Ok(count) = data.recv(&mut buffer) {
                    if self.loses == Some(rank) {
                        let question = [0x80, 0xD5, 0, 1, buffer[2], buffer[3], 0, 1];
                        control.send_to(&question, ("127.0.0.1", self.sender_control)).unwrap();
                    } else {
                        self.keep(&buffer[..count], false);
                    }
                    rank += 1;
                }
                while let Ok(count) = control.recv(&mut buffer) {
                    match buffer[1] {
                        0xD6 => self.keep(&buffer[4..count], true),
                        0xD4 => *self.seen.syncs.lock().unwrap() += 1,
                        other => panic!("paquet de contrôle {other:#x}"),
                    }
                }
            }
        });
        ports
    }

    fn keep(&self, packet: &[u8], resent: bool) {
        let (header, rest) = packet.split_at(12);
        let (rest, counter) = rest.split_at(rest.len() - 8);
        let (data, tag) = rest.split_at(rest.len() - 16);
        let mut data = data.to_vec();
        if !open(&self.key, &nonce(counter.try_into().unwrap()), &header[4..], &mut data, tag) {
            *self.seen.garbled.lock().unwrap() += 1;
            return;
        }
        self.seen.packets.lock().unwrap().push(Packet {
            sequence: u16::from_be_bytes([header[2], header[3]]),
            timestamp: u32::from_be_bytes([header[4], header[5], header[6], header[7]]),
            marker: header[1] & 0x80 != 0,
            resent,
            samples: decode_stereo(&data),
        });
    }
}
