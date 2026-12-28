//! Client RTSP d'AirPlay : requêtes texte sur une connexion TCP gardée ouverte (chiffrée
//! en AirPlay 2), et un fil qui les envoie sans jamais faire attendre l'envoi du son.

use super::airplay_failure::RtspRefusal;
use super::airplay2::airplay2_channel::{Opener, Sealer};
use crate::util::system_random::random_u64;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

const AIRPLAY1_AGENT: &str = "iTunes/7.6.2 (Windows; N;)";
/// Les systèmes 27 d'Apple refusent (403) un émetteur plus ancien ou inconnu.
const AIRPLAY2_AGENT: &str = "AirPlay/999.0.0";
/// Taille maximale des lignes d'une réponse, hors contenu.
const MAX_HEAD: u64 = 64 * 1024;

/// Réponse RTSP.
#[derive(Debug, Default)]
pub(crate) struct RtspResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl RtspResponse {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// Octets reçus, déchiffrés une fois l'association faite.
struct Incoming {
    stream: TcpStream,
    opener: Option<Opener>,
    pending: Vec<u8>,
    clear: Vec<u8>,
}

impl Read for Incoming {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(opener) = &mut self.opener else { return self.stream.read(buffer) };
        while self.clear.is_empty() {
            let mut chunk = [0u8; 4096];
            let count = self.stream.read(&mut chunk)?;
            if count == 0 {
                return Ok(0);
            }
            self.pending.extend_from_slice(&chunk[..count]);
            opener.open(&mut self.pending, &mut self.clear)?;
        }
        let count = self.clear.len().min(buffer.len());
        buffer[..count].copy_from_slice(&self.clear[..count]);
        self.clear.drain(..count);
        Ok(count)
    }
}

pub(crate) struct Rtsp {
    reader: BufReader<Incoming>,
    stream: TcpStream,
    /// Chiffrement des requêtes (AirPlay 2, association faite).
    sealer: Option<Sealer>,
    user_agent: &'static str,
    /// Identifiant de session de l'adresse `url`.
    id: u32,
    /// `rtsp://<notre ip>/<id>` : adresse de la session côté appareil.
    url: String,
    sequence: u32,
    session: Option<String>,
    /// Identifiants de l'émetteur, envoyés à chaque requête.
    client: String,
    dacp_id: String,
    active_remote: String,
}

impl Rtsp {
    pub(crate) fn connect(address: SocketAddr) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(4)).map_err(|error| io::Error::new(error.kind(), format!("connexion à {address} : {error}")))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        stream.set_nodelay(true)?;
        let local = stream.local_addr()?;
        let random = random_u64();
        let reader = BufReader::new(Incoming { stream: stream.try_clone()?, opener: None, pending: Vec::new(), clear: Vec::new() });
        Ok(Self {
            reader,
            stream,
            sealer: None,
            user_agent: AIRPLAY1_AGENT,
            id: random as u32,
            url: format!("rtsp://{}/{}", local.ip(), random as u32),
            sequence: 0,
            session: None,
            client: format!("{random:016X}"),
            dacp_id: format!("{:016X}", random.rotate_left(17)),
            active_remote: format!("{}", (random >> 32) as u32),
        })
    }

    /// Connexion d'AirPlay 2 ; une association fait calculer l'appareil plus longtemps.
    pub(crate) fn connect_airplay2(address: SocketAddr) -> io::Result<Self> {
        let rtsp = Self { user_agent: AIRPLAY2_AGENT, ..Self::connect(address)? };
        rtsp.stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(rtsp)
    }

    /// Tout ce qui suit est chiffré dans les deux sens.
    pub(crate) fn encrypt(&mut self, (sealer, opener): (Sealer, Opener)) {
        self.sealer = Some(sealer);
        self.reader.get_mut().opener = Some(opener);
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn local_ip(&self) -> io::Result<IpAddr> {
        Ok(self.stream.local_addr()?.ip())
    }

    pub(crate) fn set_session(&mut self, session: Option<String>) {
        self.session = session;
    }

    /// Envoie une requête et attend la réponse ; un statut autre que 200 est une erreur.
    pub(crate) fn request(&mut self, method: &str, uri: Option<&str>, headers: &[(&str, String)], body: Option<(&str, &[u8])>) -> io::Result<RtspResponse> {
        self.sequence += 1;
        let mut head = format!("{method} {} RTSP/1.0\r\nCSeq: {}\r\n", uri.unwrap_or(&self.url), self.sequence);
        head.push_str(&format!("User-Agent: {}\r\n", self.user_agent));
        head.push_str(&format!("Client-Instance: {}\r\nDACP-ID: {}\r\nActive-Remote: {}\r\n", self.client, self.dacp_id, self.active_remote));
        if let Some(session) = &self.session {
            head.push_str(&format!("Session: {session}\r\n"));
        }
        for (key, value) in headers {
            head.push_str(&format!("{key}: {value}\r\n"));
        }
        if let Some((content_type, data)) = body {
            head.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n", data.len()));
        }
        head.push_str("\r\n");
        let mut packet = head.into_bytes();
        if let Some((_, data)) = body {
            packet.extend_from_slice(data);
        }
        if let Some(sealer) = &mut self.sealer {
            packet = sealer.seal(&packet);
        }
        // « POST » seul ne dirait pas laquelle des requêtes d'AirPlay 2 échoue.
        let method = uri.filter(|uri| uri.starts_with('/')).map_or_else(|| method.to_string(), |uri| format!("{method} {uri}"));
        let context = |error: io::Error| io::Error::new(error.kind(), format!("{method} : {error}"));
        self.stream.write_all(&packet).map_err(context)?;
        let response = self.read_response().map_err(context)?;
        if response.status != 200 {
            return Err(io::Error::other(RtspRefusal { method, status: response.status }));
        }
        Ok(response)
    }

    fn read_response(&mut self) -> io::Result<RtspResponse> {
        let mut line = String::new();
        let mut head = (&mut self.reader).take(MAX_HEAD);
        head.read_line(&mut line)?;
        let status = parse_status(&line).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("réponse illisible : {}", line.trim())))?;
        let mut headers = Vec::new();
        loop {
            line.clear();
            if head.read_line(&mut line)? == 0 {
                break;
            }
            let text = line.trim_end();
            if text.is_empty() {
                break;
            }
            if let Some((key, value)) = text.split_once(':') {
                headers.push((key.trim().to_string(), value.trim().to_string()));
            }
        }
        let mut response = RtspResponse { status, headers, body: Vec::new() };
        let length = response.header("Content-Length").and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
        response.body.resize(length.min(1 << 20), 0);
        self.reader.read_exact(&mut response.body)?;
        Ok(response)
    }
}

/// Requête confiée au fil RTSP.
enum Job {
    /// Sans attendre la réponse. `key` : une plus récente de même clé remplace celle en
    /// attente. `fatal` : un refus de l'appareil signale aussi la connexion perdue.
    Send { method: &'static str, uri: Option<&'static str>, key: String, headers: Vec<(&'static str, String)>, body: Option<(String, Vec<u8>)>, fatal: bool },
    /// La réponse est attendue par l'appelant.
    Call { method: &'static str, headers: Vec<(&'static str, String)>, body: Option<(&'static str, &'static [u8])>, reply: mpsc::Sender<io::Result<RtspResponse>> },
}

/// Fil qui parle à l'appareil : l'envoi du son n'attend jamais une réponse lente.
pub(crate) struct RtspWorker {
    jobs: Option<mpsc::Sender<Job>>,
    /// Copie de la connexion : la fermer débloque une requête en cours à l'arrêt.
    stream: Option<TcpStream>,
    error: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl RtspWorker {
    pub(crate) fn spawn(mut rtsp: Rtsp) -> io::Result<Self> {
        let stream = rtsp.stream.try_clone().ok();
        let (sender, receiver) = mpsc::channel::<Job>();
        let error = Arc::new(Mutex::new(None));
        let failed = Arc::clone(&error);
        let thread = std::thread::Builder::new().name("karbon-airplay-rtsp".into()).spawn(move || {
            while let Ok(first) = receiver.recv() {
                let batch: Vec<Job> = std::iter::once(first).chain(receiver.try_iter()).collect();
                // Infos en retard : seule la dernière de chaque sorte part.
                let keep: Vec<bool> = (0..batch.len())
                    .map(|index| match &batch[index] {
                        Job::Send { key, .. } => !batch[index + 1..].iter().any(|later| matches!(later, Job::Send { key: other, .. } if other == key)),
                        Job::Call { .. } => true,
                    })
                    .collect();
                for (job, keep) in batch.into_iter().zip(keep) {
                    if !keep {
                        continue;
                    }
                    match job {
                        Job::Send { method, uri, headers, body, fatal, .. } => {
                            let body = body.as_ref().map(|(kind, data)| (kind.as_str(), data.as_slice()));
                            // Un refus n'est grave que pour le maintien ; une coupure l'est toujours.
                            if let Err(error) = rtsp.request(method, uri, &headers, body)
                                && (fatal || error.kind() != io::ErrorKind::Other)
                            {
                                *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.to_string());
                            }
                        }
                        Job::Call { method, headers, body, reply } => {
                            let _ = reply.send(rtsp.request(method, None, &headers, body));
                        }
                    }
                }
            }
        })?;
        Ok(Self { jobs: Some(sender), stream, error, thread: Some(thread) })
    }

    /// Signe de vie d'AirPlay 2 ; seule une coupure compte, pas un refus.
    pub(crate) fn send_feedback(&self) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Job::Send { method: "POST", uri: Some("/feedback"), key: "feedback".into(), headers: Vec::new(), body: None, fatal: false });
        }
    }

    /// Dépose une requête et rend la main aussitôt.
    pub(crate) fn send(&self, method: &'static str, key: &str, headers: Vec<(&'static str, String)>, body: Option<(&str, &[u8])>, fatal: bool) {
        let uri = (method == "OPTIONS").then_some("*");
        let body = body.map(|(kind, data)| (kind.to_string(), data.to_vec()));
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Job::Send { method, uri, key: key.to_string(), headers, body, fatal });
        }
    }

    /// Envoie une requête et attend sa réponse (au plus `timeout`).
    pub(crate) fn call(&self, method: &'static str, headers: Vec<(&'static str, String)>, body: Option<(&'static str, &'static [u8])>, timeout: Duration) -> io::Result<RtspResponse> {
        let closed = || io::Error::new(io::ErrorKind::NotConnected, "connexion AirPlay fermée");
        let (reply, answer) = mpsc::channel();
        self.jobs.as_ref().ok_or_else(closed)?.send(Job::Call { method, headers, body, reply }).map_err(|_| closed())?;
        answer.recv_timeout(timeout).map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("{method} : pas de réponse")))?
    }

    /// Échec d'une requête vitale (maintien de la connexion) depuis le dernier appel.
    pub(crate) fn error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Drop for RtspWorker {
    fn drop(&mut self) {
        // Plus d'expéditeur, connexion coupée : le fil s'arrête sans attendre l'appareil.
        self.jobs.take();
        if let Some(stream) = &self.stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn parse_status(line: &str) -> Option<u16> {
    let mut parts = line.split_whitespace();
    if !parts.next()?.starts_with("RTSP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Valeur d'un paramètre de `Transport` (« server_port=6000 »).
pub(crate) fn transport_param(transport: &str, name: &str) -> Option<u16> {
    transport.split(';').find_map(|part| part.trim().strip_prefix(name)?.strip_prefix('=')?.parse().ok())
}

#[cfg(test)]
#[path = "airplay_rtsp_tests.rs"]
mod tests;
