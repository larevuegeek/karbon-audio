//! Recherche mDNS (Bonjour) minimale : une question PTR, les réponses lues telles quelles.
//!
//! La question part d'un port quelconque : l'appareil répond alors directement à
//! l'expéditeur (RFC 6762 §6.7), sans écouter le port 5353 que Bonjour occupe déjà.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

const MDNS_ADDRESS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;

/// Une instance de service annoncée.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MdnsService {
    /// Premier label du nom d'instance (« 0011223344@Salon »).
    pub(crate) instance: String,
    pub(crate) port: u16,
    pub(crate) ip: Option<Ipv4Addr>,
    pub(crate) txt: Vec<(String, String)>,
}

impl MdnsService {
    pub(crate) fn txt(&self, key: &str) -> Option<&str> {
        self.txt.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, value)| value.as_str())
    }
}

/// Instances de `service` (« _raop._tcp.local ») qui répondent pendant `wait`, sur les
/// cartes `interfaces` (vide : celle de la route par défaut).
pub(crate) fn browse(service: &str, wait: Duration, interfaces: &[Ipv4Addr]) -> io::Result<Vec<MdnsService>> {
    let interfaces = if interfaces.is_empty() { vec![default_interface()] } else { interfaces.to_vec() };
    let sockets: Vec<UdpSocket> = interfaces.into_iter().filter_map(|ip| multicast_socket(ip).ok()).collect();
    if sockets.is_empty() {
        return Err(io::Error::other("aucune carte réseau pour la recherche Bonjour"));
    }
    let query = build_query(service);
    let target = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDRESS, MDNS_PORT));
    let mut records = Records::default();
    let deadline = Instant::now() + wait;
    let mut resend = Instant::now();
    let mut buffer = vec![0u8; 9000];
    while Instant::now() < deadline {
        // Une question par seconde : un paquet multicast se perd facilement en Wi-Fi.
        if Instant::now() >= resend {
            for socket in &sockets {
                let _ = socket.send_to(&query, target);
            }
            resend = Instant::now() + Duration::from_secs(1);
        }
        for socket in &sockets {
            while let Ok((count, SocketAddr::V4(from))) = socket.recv_from(&mut buffer) {
                records.read_packet(&buffer[..count], *from.ip());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(records.services(service))
}

/// Carte de la route vers le groupe mDNS (aucun paquet envoyé).
fn default_interface() -> Ipv4Addr {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| {
            socket.connect((MDNS_ADDRESS, MDNS_PORT))?;
            socket.local_addr()
        })
        .ok()
        .and_then(|address| match address {
            SocketAddr::V4(address) => Some(*address.ip()),
            SocketAddr::V6(_) => None,
        })
        .unwrap_or(Ipv4Addr::UNSPECIFIED)
}

/// Socket non bloquante liée à une carte, multicast sortant par cette même carte.
fn multicast_socket(ip: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((ip, 0))?;
    socket.set_multicast_ttl_v4(2)?;
    if !ip.is_unspecified() {
        set_multicast_interface(&socket, ip)?;
    }
    socket.set_nonblocking(true)?;
    Ok(socket)
}

#[cfg(unix)]
fn set_multicast_interface(socket: &UdpSocket, ip: Ipv4Addr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn setsockopt(socket: i32, level: i32, name: i32, value: *const std::ffi::c_void, length: u32) -> i32;
    }
    const IPPROTO_IP: i32 = 0;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const IP_MULTICAST_IF: i32 = 32;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const IP_MULTICAST_IF: i32 = 9;
    // `in_addr` : les octets de l'adresse dans l'ordre du réseau.
    let address = ip.octets();
    // SAFETY : descripteur valide, valeur de 4 octets lue pendant l'appel seulement.
    let result = unsafe { setsockopt(socket.as_raw_fd(), IPPROTO_IP, IP_MULTICAST_IF, address.as_ptr().cast(), 4) };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(windows)]
fn set_multicast_interface(socket: &UdpSocket, ip: Ipv4Addr) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{IP_MULTICAST_IF, IPPROTO_IP, setsockopt};
    let address = ip.octets();
    // SAFETY : socket valide, valeur de 4 octets lue pendant l'appel seulement.
    let result = unsafe { setsockopt(socket.as_raw_socket() as usize, IPPROTO_IP, IP_MULTICAST_IF, address.as_ptr(), 4) };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Question PTR pour `service`.
pub(crate) fn build_query(service: &str) -> Vec<u8> {
    let mut query = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    write_name(&mut query, service);
    query.extend_from_slice(&TYPE_PTR.to_be_bytes());
    query.extend_from_slice(&1u16.to_be_bytes());
    query
}

pub(crate) fn write_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}

/// Enregistrements accumulés au fil des réponses ; noms en minuscules.
#[derive(Default)]
pub(crate) struct Records {
    /// Service → instances (noms complets).
    ptr: HashMap<String, Vec<String>>,
    /// Instance → (hôte, port).
    srv: HashMap<String, (String, u16)>,
    txt: HashMap<String, Vec<(String, String)>>,
    a: HashMap<String, Ipv4Addr>,
    /// Instance → adresse de l'expéditeur, si l'enregistrement A manque.
    source: HashMap<String, Ipv4Addr>,
    /// Nom complet → premier label tel qu'annoncé.
    label: HashMap<String, String>,
}

impl Records {
    pub(crate) fn read_packet(&mut self, packet: &[u8], from: Ipv4Addr) {
        let _ = self.try_read(packet, from);
    }

    fn try_read(&mut self, packet: &[u8], from: Ipv4Addr) -> Option<()> {
        if packet.len() < 12 || packet[2] & 0x80 == 0 {
            return None; // pas une réponse
        }
        let count = |at: usize| usize::from(u16::from_be_bytes([packet[at], packet[at + 1]]));
        let (questions, records) = (count(4), count(6) + count(8) + count(10));
        let mut position = 12;
        for _ in 0..questions {
            position = read_name(packet, position)?.1 + 4;
        }
        for _ in 0..records {
            let (labels, after) = read_name(packet, position)?;
            let head = packet.get(after..after + 10)?;
            let kind = u16::from_be_bytes([head[0], head[1]]);
            let length = usize::from(u16::from_be_bytes([head[8], head[9]]));
            let start = after + 10;
            let data = packet.get(start..start + length)?;
            let name = join(&labels);
            match kind {
                TYPE_PTR => {
                    let (target, _) = read_name(packet, start)?;
                    let full = join(&target);
                    if let Some(first) = target.first() {
                        self.label.insert(full.clone(), first.clone());
                    }
                    self.source.insert(full.clone(), from);
                    let list = self.ptr.entry(name).or_default();
                    if !list.contains(&full) {
                        list.push(full);
                    }
                }
                TYPE_SRV if length >= 7 => {
                    let port = u16::from_be_bytes([data[4], data[5]]);
                    let (host, _) = read_name(packet, start + 6)?;
                    self.source.insert(name.clone(), from);
                    self.srv.insert(name, (join(&host), port));
                }
                TYPE_TXT => {
                    self.txt.insert(name, parse_txt(data));
                }
                TYPE_A if length == 4 => {
                    self.a.insert(name, Ipv4Addr::new(data[0], data[1], data[2], data[3]));
                }
                _ => {}
            }
            position = start + length;
        }
        Some(())
    }

    pub(crate) fn services(&self, service: &str) -> Vec<MdnsService> {
        let key = service.trim_end_matches('.').to_ascii_lowercase();
        let Some(instances) = self.ptr.get(&key) else { return Vec::new() };
        instances
            .iter()
            .filter_map(|full| {
                let (host, port) = self.srv.get(full)?;
                Some(MdnsService {
                    instance: self.label.get(full).cloned().unwrap_or_default(),
                    port: *port,
                    ip: self.a.get(host).copied().or_else(|| self.source.get(full).copied()),
                    txt: self.txt.get(full).cloned().unwrap_or_default(),
                })
            })
            .collect()
    }
}

fn join(labels: &[String]) -> String {
    labels.iter().map(|label| label.to_lowercase()).collect::<Vec<_>>().join(".")
}

/// Nom DNS à `position`, pointeurs de compression compris ; rend les labels et la fin du nom.
pub(crate) fn read_name(packet: &[u8], mut position: usize) -> Option<(Vec<String>, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    // Garde-fou contre les boucles de pointeurs.
    for _ in 0..64 {
        let length = usize::from(*packet.get(position)?);
        match length {
            0 => return Some((labels, end.unwrap_or(position + 1))),
            pointer if pointer & 0xC0 == 0xC0 => {
                let target = ((pointer & 0x3F) << 8) | usize::from(*packet.get(position + 1)?);
                end.get_or_insert(position + 2);
                position = target;
            }
            length => {
                let raw = packet.get(position + 1..position + 1 + length)?;
                labels.push(String::from_utf8_lossy(raw).into_owned());
                position += 1 + length;
            }
        }
    }
    None
}

fn parse_txt(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut position = 0;
    while position < data.len() {
        let length = usize::from(data[position]);
        let Some(entry) = data.get(position + 1..position + 1 + length) else { break };
        let entry = String::from_utf8_lossy(entry);
        match entry.split_once('=') {
            Some((key, value)) => out.push((key.to_string(), value.to_string())),
            None if !entry.is_empty() => out.push((entry.to_string(), String::new())),
            None => {}
        }
        position += 1 + length;
    }
    out
}

#[cfg(test)]
#[path = "airplay_mdns_tests.rs"]
mod tests;
