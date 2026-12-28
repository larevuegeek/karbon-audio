//! Session AirPlay : poignée de main RTSP, horloge, envoi cadencé des paquets audio.
//!
//! La session reste ouverte d'une sortie à l'autre (une piste après l'autre) : la sortie
//! du lecteur dépose ses échantillons dans `Feed`, le fil d'envoi les prend au rythme de
//! l'horloge et compte ce que l'appareil a joué. L'appareil joue un paquet environ 2 s
//! après son envoi.

use super::airplay_alac::{FRAMES_PER_PACKET, encode_stereo};
use super::airplay_crypto::Cipher;
use super::airplay_device::{AirplayDevice, AirplayDisplay, AirplayEncryption};
use super::airplay_rtsp::{Rtsp, RtspWorker, transport_param};
use super::airplay_volume::{DeviceVolume, parse_volume, volume_body};
use super::airplay2::airplay2_connection::Airplay2Link;
use crate::util::base64::base64_encode_unpadded;
use crate::util::system_random::random_u64;
use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const SAMPLE_RATE: u32 = 44_100;
/// Latence annoncée dans la synchro ; l'appareil y ajoute la sienne (`Audio-Latency`).
pub(super) const DECLARED_LATENCY: u64 = 77_175;
/// Latence propre à l'appareil quand il ne la donne pas.
pub(super) const DEFAULT_DEVICE_LATENCY: u64 = 11_025;
/// Avance d'envoi sur l'horloge : absorbe l'imprécision des réveils (15 ms sous Windows).
const LEAD: u64 = 4_410;
/// Échantillons d'avance acceptés de la sortie (trames), au-delà elle attend.
pub(crate) const FEED_FRAMES: usize = SAMPLE_RATE as usize / 2;
/// Sans sortie branchée pendant ce délai, la session est fermée.
const IDLE_GRACE: Duration = Duration::from_secs(30);
/// Silence envoyé après le départ d'une sortie, le temps que la suivante arrive.
const MAX_SILENCE: u64 = 3 * SAMPLE_RATE as u64;
/// Paquets gardés pour les retransmissions (~4 s).
const HISTORY: usize = 512;
const KEEPALIVE: Duration = Duration::from_secs(10);
/// Attente maximale d'une réponse attendue (FLUSH, TEARDOWN).
const RTSP_WAIT: Duration = Duration::from_secs(6);
/// Un appareil qui ignore la question du volume ne retarde pas trop la lecture.
const VOLUME_WAIT: Duration = Duration::from_secs(2);

/// Ce que l'appareil affiche pendant la lecture.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// Pochette JPEG, de préférence réduite (600 px suffisent à l'appareil).
    pub artwork_jpeg: Option<Vec<u8>>,
    pub duration_seconds: Option<f64>,
}

/// Affichage demandé : nouvelles infos (ou seulement la position), position entendue.
pub(crate) struct DisplayRequest {
    pub(crate) info: Option<NowPlaying>,
    pub(crate) position_seconds: f64,
}

/// Échange entre la sortie du lecteur et le fil d'envoi.
pub(crate) struct Feed {
    /// Échantillons stéréo entrelacés en attente d'envoi.
    pub(crate) samples: VecDeque<i16>,
    /// Sortie branchée.
    pub(crate) attached: Option<u64>,
    pub(crate) paused: bool,
    /// L'appareil doit jeter ce qu'il a en tampon.
    pub(crate) flush: bool,
    /// Trames de la sortie prises par l'envoi, et entendues, depuis le dernier vidage.
    pub(crate) taken: u64,
    pub(crate) heard: u64,
    marks: VecDeque<(u64, u64)>,
    pub(crate) detached_at: Instant,
    pub(crate) display: Option<DisplayRequest>,
    /// Session perdue (message) : la sortie le rend en erreur.
    pub(crate) error: Option<String>,
    pub(crate) stop: bool,
}

impl Feed {
    /// Vidage : rien en attente, compteurs à zéro.
    pub(crate) fn reset(&mut self) {
        self.samples.clear();
        self.taken = 0;
        self.heard = 0;
        self.marks.clear();
    }
}

pub(crate) struct Session {
    pub(crate) device: AirplayDevice,
    pub(crate) latency_frames: u64,
    pub(crate) airplay2: bool,
    feed: Mutex<Feed>,
    /// Réveille la sortie (place libérée, trames entendues) et l'envoi (échantillons déposés).
    pub(crate) changed: Condvar,
    dead: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    /// Ouvre la session avec l'appareil et lance l'envoi.
    pub(crate) fn open(device: &AirplayDevice, volume: &DeviceVolume) -> io::Result<Arc<Self>> {
        let (connection, level) = Connection::open(device)?;
        Self::start(device, connection, level, volume)
    }

    /// Lance l'envoi sur une connexion prête ; `level` : volume lu sur l'appareil.
    pub(super) fn start(device: &AirplayDevice, connection: Connection, level: Option<f32>, volume: &DeviceVolume) -> io::Result<Arc<Self>> {
        volume.opened(level);
        let session = Arc::new(Self {
            device: device.clone(),
            latency_frames: connection.latency,
            airplay2: connection.airplay2.is_some(),
            feed: Mutex::new(Feed {
                samples: VecDeque::with_capacity(FEED_FRAMES * 2 + FRAMES_PER_PACKET * 2),
                attached: None,
                paused: false,
                flush: false,
                taken: 0,
                heard: 0,
                marks: VecDeque::new(),
                detached_at: Instant::now(),
                display: None,
                error: None,
                stop: false,
            }),
            changed: Condvar::new(),
            dead: AtomicBool::new(false),
            thread: Mutex::new(None),
        });
        let streamer = Streamer::new(connection, Arc::clone(&session), device.display, volume.clone());
        let thread = std::thread::Builder::new().name("karbon-airplay".into()).spawn(move || streamer.run())?;
        *session.thread.lock().unwrap_or_else(PoisonError::into_inner) = Some(thread);
        Ok(session)
    }

    pub(crate) fn feed(&self) -> MutexGuard<'_, Feed> {
        self.feed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }

    /// Ferme la session (TEARDOWN) et attend la fin de l'envoi.
    pub(crate) fn shutdown(&self) {
        self.feed().stop = true;
        self.changed.notify_all();
        if let Some(thread) = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = thread.join();
        }
    }
}

// ----- Connexion -----

/// Paquets envoyés (numéro, paquet), gardés pour les retransmissions.
type History = Arc<Mutex<VecDeque<(u16, Vec<u8>)>>>;

pub(super) struct Connection {
    /// Requêtes au fil RTSP : l'envoi n'attend que FLUSH et TEARDOWN.
    pub(super) rtsp: RtspWorker,
    pub(super) audio: UdpSocket,
    pub(super) control_address: SocketAddr,
    pub(super) cipher: Option<Cipher>,
    pub(super) ssrc: u32,
    pub(super) sequence: u16,
    /// Horodatage RTP de la prochaine trame à envoyer.
    pub(super) head: u64,
    /// Délai entre l'envoi d'une trame et son écoute.
    pub(super) latency: u64,
    /// Présent en AirPlay 2 seulement.
    pub(super) airplay2: Option<Airplay2Link>,
    pub(super) channels: Channels,
}

/// Compteurs d'une connexion, pour les diagnostics.
#[derive(Debug, Default)]
pub(super) struct LinkStats {
    /// Questions d'horloge de l'appareil.
    pub(super) clock: AtomicU64,
    pub(super) sent: AtomicU64,
    pub(super) resent: AtomicU64,
}

/// Nos ports de contrôle et d'horloge, à l'écoute, et leurs fils.
pub(super) struct Channels {
    control: Arc<UdpSocket>,
    pub(super) control_port: u16,
    pub(super) timing_port: u16,
    history: History,
    stats: Arc<LinkStats>,
    _helpers: Helpers,
}

impl Channels {
    pub(super) fn open(stats: Arc<LinkStats>) -> io::Result<Self> {
        let bind = || -> io::Result<UdpSocket> {
            let socket = UdpSocket::bind(("0.0.0.0", 0))?;
            socket.set_read_timeout(Some(Duration::from_millis(200)))?;
            Ok(socket)
        };
        let control = Arc::new(bind()?);
        let timing = bind()?;
        let (control_port, timing_port) = (control.local_addr()?.port(), timing.local_addr()?.port());
        let history = Arc::new(Mutex::new(VecDeque::with_capacity(HISTORY)));
        let mut helpers = Helpers { threads: Vec::new(), stop: Arc::new(AtomicBool::new(false)) };
        helpers.threads.push(spawn_timing(timing, Arc::clone(&stats), Arc::clone(&helpers.stop))?);
        helpers.threads.push(spawn_control(Arc::clone(&control), Arc::clone(&history), Arc::clone(&stats), Arc::clone(&helpers.stop))?);
        Ok(Self { control, control_port, timing_port, history, stats, _helpers: helpers })
    }
}

/// Fils d'horloge et de contrôle, arrêtés avec la connexion.
struct Helpers {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for Helpers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Connection {
    /// Ouvre la connexion et lit le volume de l'appareil (`None` s'il ne le donne pas).
    fn open(device: &AirplayDevice) -> io::Result<(Self, Option<f32>)> {
        let connection = Self::handshake(device)?;
        match connection.ask_volume() {
            Ok(level) => Ok((connection, level)),
            // Question sans réponse : cette connexion n'est plus fiable, une neuve sans la poser.
            Err(_) => {
                drop(connection);
                Ok((Self::handshake(device)?, None))
            }
        }
    }

    fn handshake(device: &AirplayDevice) -> io::Result<Self> {
        let address = SocketAddr::new(device.ip.into(), device.port);
        let mut rtsp = Rtsp::connect(address)?;
        let local_ip = rtsp.local_ip()?;
        let cipher = match device.encryption {
            AirplayEncryption::None => None,
            AirplayEncryption::Rsa => Some(Cipher::random()?),
        };
        rtsp.request("OPTIONS", Some("*"), &[], None)?;
        let sdp = announce_sdp(random_u64() as u32, &local_ip.to_string(), &device.ip.to_string(), cipher.as_ref())?;
        rtsp.request("ANNOUNCE", None, &[], Some(("application/sdp", sdp.as_bytes())))?;

        // L'appareil interroge notre horloge dès la configuration : les ports écoutent avant.
        let channels = Channels::open(Arc::default())?;
        let (control_port, timing_port) = (channels.control_port, channels.timing_port);
        let transport = format!("RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={control_port};timing_port={timing_port}");
        let setup = rtsp.request("SETUP", None, &[("Transport", transport)], None)?;
        let session = setup.header("Session").map(|value| value.split(';').next().unwrap_or(value).trim().to_string());
        let reply = setup.header("Transport").unwrap_or_default();
        let (Some(session), Some(server_port)) = (session, transport_param(reply, "server_port")) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "SETUP : réponse incomplète"));
        };
        let remote_control = transport_param(reply, "control_port").unwrap_or(server_port + 1);
        rtsp.set_session(Some(session));

        let audio = UdpSocket::bind(("0.0.0.0", 0))?;
        audio.connect((device.ip, server_port))?;
        let random = random_u64();
        let (sequence, head) = (random as u16, u64::from((random >> 16) as u32));
        let rtp_info = format!("seq={sequence};rtptime={}", head as u32);
        let record = rtsp.request("RECORD", None, &[("Range", "npt=0-".into()), ("RTP-Info", rtp_info)], None)?;
        let device_latency = record.header("Audio-Latency").and_then(|value| value.parse().ok()).unwrap_or(DEFAULT_DEVICE_LATENCY);

        Ok(Self { rtsp: RtspWorker::spawn(rtsp)?, audio, control_address: SocketAddr::new(device.ip.into(), remote_control), cipher, ssrc: (random >> 32) as u32, sequence, head, latency: DECLARED_LATENCY + device_latency, airplay2: None, channels })
    }

    /// Volume actuel de l'appareil ; `None` s'il refuse de le donner, erreur s'il ne répond pas.
    fn ask_volume(&self) -> io::Result<Option<f32>> {
        match self.rtsp.call("GET_PARAMETER", Vec::new(), Some(("text/parameters", b"volume\r\n")), VOLUME_WAIT) {
            Ok(answer) => Ok(parse_volume(&answer.body)),
            Err(error) if error.kind() == io::ErrorKind::Other => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Règle le volume de l'appareil, sans attendre sa réponse.
    fn set_volume(&self, level: f32) {
        self.rtsp.send("SET_PARAMETER", "volume", Vec::new(), Some(("text/parameters", volume_body(level).as_bytes())), false);
    }

    /// L'appareil jette ce qu'il a en tampon ; la suite reprend à `sequence`/`head`.
    fn flush(&mut self) -> io::Result<()> {
        let rtp_info = format!("seq={};rtptime={}", self.sequence, self.head as u32);
        self.rtsp.call("FLUSH", vec![("RTP-Info", rtp_info)], None, RTSP_WAIT).map(drop)
    }

    /// Infos d'affichage, sans attendre l'appareil ; un refus n'interrompt pas la lecture.
    fn set_parameter(&self, content_type: &str, body: &[u8], rtptime: u32) {
        let info = format!("rtptime={rtptime}");
        self.rtsp.send("SET_PARAMETER", content_type, vec![("RTP-Info", info)], Some((content_type, body)), false);
    }

    fn keepalive(&self) {
        match self.airplay2 {
            Some(_) => self.rtsp.send_feedback(),
            None => self.rtsp.send("OPTIONS", "keepalive", Vec::new(), None, true),
        }
    }

    fn keepalive_interval(&self) -> Duration {
        if self.airplay2.is_some() { Airplay2Link::FEEDBACK } else { KEEPALIVE }
    }

    fn teardown(&self) {
        let body = self.airplay2.as_ref().map(|_| Airplay2Link::TEARDOWN_BODY);
        let _ = self.rtsp.call("TEARDOWN", Vec::new(), body, RTSP_WAIT);
    }

    /// Paquet de synchro : la trame `now_ts` correspond à notre horloge actuelle.
    fn sync(&self, now_ts: u64, first: bool) {
        let _ = self.channels.control.send_to(&sync_packet(now_ts, ntp_now(), first), self.control_address);
    }

    fn send(&mut self, payload: &[u8], marker: bool) {
        let mut packet = audio_packet(self.sequence, self.head as u32, self.ssrc, marker, payload);
        if let Some(link) = &mut self.airplay2 {
            link.seal(&mut packet);
        }
        let _ = self.audio.send(&packet);
        self.channels.stats.sent.fetch_add(1, Ordering::Relaxed);
        let mut history = self.channels.history.lock().unwrap_or_else(PoisonError::into_inner);
        if history.len() >= HISTORY {
            history.pop_front();
        }
        history.push_back((self.sequence, packet));
        self.sequence = self.sequence.wrapping_add(1);
        self.head += FRAMES_PER_PACKET as u64;
    }
}

// ----- Envoi -----

struct Streamer {
    connection: Connection,
    session: Arc<Session>,
    display: AirplayDisplay,
    volume: DeviceVolume,
    info: Option<NowPlaying>,
    /// (horodatage, instant) d'ancrage de l'horloge RTP.
    anchor: (u64, Instant),
    /// Horodatage du premier paquet après la dernière reprise.
    restarted_at: u64,
    /// L'appareil n'a plus rien en attente : la ligne de temps repart au prochain paquet.
    flushed: bool,
    marker: bool,
    silence: u64,
    last_sync: Instant,
    last_keepalive: Instant,
    pcm: Vec<i16>,
    payload: Vec<u8>,
}

impl Streamer {
    fn new(connection: Connection, session: Arc<Session>, display: AirplayDisplay, volume: DeviceVolume) -> Self {
        let now = Instant::now();
        Self {
            anchor: (connection.head, now),
            restarted_at: connection.head,
            connection,
            session,
            display,
            volume,
            info: None,
            flushed: true,
            marker: true,
            silence: 0,
            last_sync: now,
            last_keepalive: now,
            pcm: vec![0; FRAMES_PER_PACKET * 2],
            payload: Vec::with_capacity(1500),
        }
    }

    fn run(mut self) {
        loop {
            match self.step() {
                Ok(true) => {}
                Ok(false) => {
                    self.connection.teardown();
                    break;
                }
                Err(error) => {
                    self.session.feed().error = Some(format!("AirPlay — {} : {error}", self.session.device.name));
                    break;
                }
            }
        }
        self.session.dead.store(true, Ordering::Release);
        self.session.changed.notify_all();
    }

    fn now_ts(&self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.anchor.1);
        self.anchor.0 + (elapsed.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000) as u64
    }

    /// Horodatage joué en ce moment par l'appareil.
    fn playing_ts(&self, now: Instant) -> u64 {
        self.now_ts(now).saturating_sub(self.connection.latency)
    }

    /// La ligne de temps repart : le prochain paquet sera joué après la latence.
    fn restart(&mut self, now: Instant) {
        self.anchor = (self.connection.head, now);
        self.restarted_at = self.connection.head;
        self.flushed = false;
        self.marker = true;
        self.silence = 0;
        self.connection.sync(self.connection.head, true);
        self.last_sync = now;
    }

    fn periodic(&mut self, now: Instant) -> io::Result<()> {
        if !self.flushed && now.duration_since(self.last_sync) >= Duration::from_secs(1) {
            self.connection.sync(self.now_ts(now), false);
            self.last_sync = now;
        }
        if now.duration_since(self.last_keepalive) >= self.connection.keepalive_interval() {
            self.connection.keepalive();
            self.last_keepalive = now;
        }
        match self.connection.rtsp.error() {
            Some(error) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, error)),
            None => Ok(()),
        }
    }

    fn flush_device(&mut self) -> io::Result<()> {
        if !self.flushed {
            self.connection.flush()?;
            self.flushed = true;
        }
        Ok(())
    }

    /// Attend un changement de la sortie (au plus `wait`).
    fn wait<'a>(&self, feed: MutexGuard<'a, Feed>, wait: Duration) -> MutexGuard<'a, Feed> {
        self.session.changed.wait_timeout(feed, wait).map_or_else(|poisoned| poisoned.into_inner().0, |(feed, _)| feed)
    }

    /// Un tour ; `Ok(false)` : session à fermer.
    fn step(&mut self) -> io::Result<bool> {
        let now = Instant::now();
        let mut feed = self.session.feed();
        if feed.stop {
            return Ok(false);
        }
        if std::mem::take(&mut feed.flush) {
            drop(feed);
            self.flush_device()?;
            feed = self.session.feed();
        }
        let display = feed.display.take();
        drop(feed);
        if let Some(level) = self.volume.take_wanted() {
            self.connection.set_volume(level);
        }
        if let Some(display) = display {
            self.request_display(display);
        }
        let session = Arc::clone(&self.session);
        let mut feed = session.feed();

        if feed.attached.is_none() {
            return self.idle(feed, now);
        }
        if feed.paused || (self.flushed && feed.samples.is_empty()) {
            drop(feed);
            if self.session.feed().paused {
                self.flush_device()?;
            }
            self.periodic(now)?;
            let feed = self.session.feed();
            drop(self.wait(feed, Duration::from_millis(10)));
            return Ok(true);
        }
        // Reprise, ou trop de retard (envoi bloqué) : les paquets arriveraient après leur heure.
        if self.flushed || self.now_ts(now) > self.connection.head + u64::from(SAMPLE_RATE) {
            self.restart(now);
        }
        if self.connection.head >= self.now_ts(now) + LEAD {
            self.update_heard(&mut feed, now);
            drop(self.wait(feed, Duration::from_millis(4)));
            self.periodic(now)?;
            return Ok(true);
        }
        let available = feed.samples.len() / 2;
        let late = self.connection.head <= self.now_ts(now) + LEAD / 2;
        if available < FRAMES_PER_PACKET && !late {
            drop(self.wait(feed, Duration::from_millis(2)));
            return Ok(true);
        }
        // Ce qui manque (sortie en retard, fin de piste) est complété par du silence.
        let taken = available.min(FRAMES_PER_PACKET);
        for (slot, sample) in self.pcm.iter_mut().zip(feed.samples.drain(..taken * 2).chain(std::iter::repeat(0))) {
            *slot = sample;
        }
        self.send_packet();
        feed.taken += taken as u64;
        let mark = (self.connection.head, feed.taken);
        feed.marks.push_back(mark);
        self.update_heard(&mut feed, now);
        drop(feed);
        self.session.changed.notify_all();
        self.periodic(now)?;
        Ok(true)
    }

    fn update_heard(&self, feed: &mut Feed, now: Instant) {
        let playing = self.playing_ts(now);
        while let Some(&(end, taken)) = feed.marks.front() {
            if end > playing {
                break;
            }
            feed.heard = taken;
            feed.marks.pop_front();
        }
    }

    /// Aucune sortie branchée : du silence le temps que la suivante arrive, puis on se tait.
    fn idle(&mut self, feed: MutexGuard<'_, Feed>, now: Instant) -> io::Result<bool> {
        let detached_at = feed.detached_at;
        drop(feed);
        if now.duration_since(detached_at) > IDLE_GRACE {
            return Ok(false);
        }
        if !self.flushed && self.silence >= MAX_SILENCE {
            self.flush_device()?;
        }
        if !self.flushed && self.connection.head < self.now_ts(now) + LEAD {
            self.pcm.fill(0);
            self.send_packet();
            self.silence += FRAMES_PER_PACKET as u64;
        } else {
            let feed = self.session.feed();
            drop(self.wait(feed, Duration::from_millis(if self.flushed { 20 } else { 4 })));
        }
        self.periodic(now)?;
        Ok(true)
    }

    /// Affiche les infos et la progression ; après un vidage, la position vaut pour le
    /// premier paquet de la reprise.
    fn request_display(&mut self, request: DisplayRequest) {
        if let Some(info) = request.info {
            self.info = Some(info);
            let start = self.connection.head as u32;
            if let Some(info) = &self.info {
                if self.display.text {
                    let item = dmap_item(&info.title, info.artist.as_deref(), info.album.as_deref());
                    self.connection.set_parameter("application/x-dmap-tagged", &item, start);
                }
                if self.display.artwork
                    && let Some(artwork) = &info.artwork_jpeg
                {
                    self.connection.set_parameter("image/jpeg", artwork, start);
                }
            }
        }
        let Some(duration) = self.info.as_ref().and_then(|info| info.duration_seconds) else { return };
        if !self.display.progress {
            return;
        }
        let playing = self.playing_ts(Instant::now());
        let reference = if self.flushed { self.connection.head } else { playing.max(self.restarted_at) };
        let rate = f64::from(SAMPLE_RATE);
        let start = reference.saturating_sub((request.position_seconds.max(0.0) * rate) as u64);
        let end = start + (duration.max(0.0) * rate) as u64;
        let body = format!("progress: {}/{}/{}\r\n", start as u32, reference as u32, end as u32);
        self.connection.set_parameter("text/parameters", body.as_bytes(), start as u32);
    }

    fn send_packet(&mut self) {
        encode_stereo(&self.pcm, &mut self.payload);
        if let Some(cipher) = &self.connection.cipher {
            cipher.encrypt(&mut self.payload);
        }
        let marker = std::mem::take(&mut self.marker);
        let payload = std::mem::take(&mut self.payload);
        self.connection.send(&payload, marker);
        self.payload = payload;
    }
}

// ----- Paquets -----

fn audio_packet(sequence: u16, timestamp: u32, ssrc: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(12 + payload.len());
    packet.push(0x80);
    packet.push(if marker { 0xE0 } else { 0x60 });
    packet.extend_from_slice(&sequence.to_be_bytes());
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.extend_from_slice(&ssrc.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

fn sync_packet(now_ts: u64, ntp: [u8; 8], first: bool) -> [u8; 20] {
    let mut packet = [0u8; 20];
    packet[0] = if first { 0x90 } else { 0x80 };
    packet[1] = 0xD4;
    packet[3] = 0x07;
    packet[4..8].copy_from_slice(&(now_ts.wrapping_sub(DECLARED_LATENCY) as u32).to_be_bytes());
    packet[8..16].copy_from_slice(&ntp);
    packet[16..20].copy_from_slice(&(now_ts as u32).to_be_bytes());
    packet
}

/// Fiche DAAP du morceau (`mlit` : titre, artiste, album).
fn dmap_item(title: &str, artist: Option<&str>, album: Option<&str>) -> Vec<u8> {
    let mut inner = Vec::new();
    for (code, value) in [(b"minm", Some(title)), (b"asar", artist), (b"asal", album)] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            dmap_tag(&mut inner, code, value.as_bytes());
        }
    }
    let mut out = Vec::with_capacity(inner.len() + 8);
    dmap_tag(&mut out, b"mlit", &inner);
    out
}

fn dmap_tag(out: &mut Vec<u8>, code: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(code);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

/// Annonce SDP : ALAC 16 bits 44,1 kHz stéréo, trames de 352.
fn announce_sdp(session: u32, local_ip: &str, remote_ip: &str, cipher: Option<&Cipher>) -> io::Result<String> {
    let mut sdp = format!(
        "v=0\r\no=iTunes {session} 0 IN IP4 {local_ip}\r\ns=iTunes\r\nc=IN IP4 {remote_ip}\r\nt=0 0\r\n\
         m=audio 0 RTP/AVP 96\r\na=rtpmap:96 AppleLossless\r\n\
         a=fmtp:96 {FRAMES_PER_PACKET} 0 16 40 10 14 2 255 0 0 {SAMPLE_RATE}\r\n"
    );
    if let Some(cipher) = cipher {
        sdp.push_str(&format!("a=rsaaeskey:{}\r\na=aesiv:{}\r\n", base64_encode_unpadded(&cipher.wrapped_key()?), base64_encode_unpadded(&cipher.iv)));
    }
    Ok(sdp)
}

/// Horloge NTP (secondes depuis 1900, 32.32), monotone pendant la session.
fn ntp_now() -> [u8; 8] {
    static BASE: OnceLock<(Instant, Duration)> = OnceLock::new();
    let (start, unix) = BASE.get_or_init(|| (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()));
    let time = *unix + start.elapsed();
    let seconds = u64::from((time.as_secs() + 2_208_988_800) as u32);
    let fraction = (u64::from(time.subsec_nanos()) << 32) / 1_000_000_000;
    ((seconds << 32) | fraction).to_be_bytes()
}

/// Répond aux questions d'horloge de l'appareil.
fn spawn_timing(socket: UdpSocket, stats: Arc<LinkStats>, stop: Arc<AtomicBool>) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("karbon-airplay-timing".into()).spawn(move || {
        let mut buffer = [0u8; 128];
        while !stop.load(Ordering::Acquire) {
            let Ok((count, from)) = socket.recv_from(&mut buffer) else { continue };
            if count < 32 || buffer[1] & 0x7F != 0x52 {
                continue;
            }
            let mut reply = [0u8; 32];
            reply[0] = 0x80;
            reply[1] = 0xD3;
            reply[3] = 0x07;
            reply[8..16].copy_from_slice(&buffer[24..32]);
            reply[16..24].copy_from_slice(&ntp_now());
            reply[24..32].copy_from_slice(&ntp_now());
            let _ = socket.send_to(&reply, from);
            stats.clock.fetch_add(1, Ordering::Relaxed);
        }
    })
}

/// Renvoie les paquets perdus que l'appareil réclame.
fn spawn_control(socket: Arc<UdpSocket>, history: History, stats: Arc<LinkStats>, stop: Arc<AtomicBool>) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("karbon-airplay-control".into()).spawn(move || {
        let mut buffer = [0u8; 128];
        while !stop.load(Ordering::Acquire) {
            let Ok((count, from)) = socket.recv_from(&mut buffer) else { continue };
            if count < 8 || buffer[1] & 0x7F != 0x55 {
                continue;
            }
            let first = u16::from_be_bytes([buffer[4], buffer[5]]);
            let missing = u16::from_be_bytes([buffer[6], buffer[7]]).min(128);
            let history = history.lock().unwrap_or_else(PoisonError::into_inner);
            for offset in 0..missing {
                let sequence = first.wrapping_add(offset);
                if let Some((_, packet)) = history.iter().find(|(number, _)| *number == sequence) {
                    let mut resend = Vec::with_capacity(4 + packet.len());
                    resend.extend_from_slice(&[0x80, 0xD6, 0x00, 0x01]);
                    resend.extend_from_slice(packet);
                    let _ = socket.send_to(&resend, from);
                    stats.resent.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    })
}

#[cfg(test)]
#[path = "airplay_session_tests.rs"]
pub(crate) mod tests;
