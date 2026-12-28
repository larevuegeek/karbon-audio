//! Canal des événements : l'appareil nous y envoie des commandes chiffrées (volume, touches
//! de sa télécommande). Il attend une réponse à chacune ; leur contenu ne sert pas encore.

use super::airplay2_channel::{Opener, Sealer};
use super::airplay2_plist::Plist;
use super::airplay2_report::Journal;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Certains récepteurs n'écoutent qu'un peu après avoir donné le port.
const ATTEMPTS: u32 = 10;
const RETRY: Duration = Duration::from_millis(300);
/// Sous Windows, fermer la connexion ne réveille pas une lecture en cours.
const POLL: Duration = Duration::from_millis(200);
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 1 << 20;

pub(crate) struct EventChannel {
    stream: TcpStream,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EventChannel {
    pub(super) fn open(address: SocketAddr, keys: (Sealer, Opener), journal: Journal) -> io::Result<Self> {
        let mut attempt = 1;
        let stream = loop {
            match TcpStream::connect_timeout(&address, Duration::from_secs(4)) {
                Ok(stream) => break stream,
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused && attempt < ATTEMPTS => attempt += 1,
                Err(error) => return Err(io::Error::new(error.kind(), format!("canal des événements : {error}"))),
            }
            std::thread::sleep(RETRY);
        };
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let incoming = stream.try_clone()?;
        incoming.set_read_timeout(Some(POLL))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new().name("karbon-airplay-events".into()).spawn(move || {
            if let Err(error) = serve(incoming, keys, &journal, &stopped) {
                journal.log(format!("canal des événements fermé : {error}"));
            }
        })?;
        Ok(Self { stream, stop, thread: Some(thread) })
    }
}

impl Drop for EventChannel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.stream.shutdown(Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(mut stream: TcpStream, (mut sealer, mut opener): (Sealer, Opener), journal: &Journal, stop: &AtomicBool) -> io::Result<()> {
    let (mut pending, mut clear) = (Vec::new(), Vec::new());
    let mut chunk = [0u8; 4096];
    loop {
        while let Some(event) = take_event(&mut clear)? {
            journal.log(format!("événement de l'appareil : {}", event.summary));
            let answer = format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Length: 0\r\nAudio-Latency: 0\r\n\r\n", event.sequence);
            stream.write_all(&sealer.seal(answer.as_bytes()))?;
        }
        let count = match stream.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(_) if stop.load(Ordering::Acquire) => return Ok(()),
            Err(error) if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => continue,
            Err(error) => return Err(error),
        };
        pending.extend_from_slice(&chunk[..count]);
        opener.open(&mut pending, &mut clear)?;
    }
}

#[derive(Debug, PartialEq)]
struct Event {
    sequence: u32,
    /// Requête et noms de ses champs, pour le journal.
    summary: String,
}

/// Retire de `clear` la première requête entière.
fn take_event(clear: &mut Vec<u8>) -> io::Result<Option<Event>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "événement illisible");
    let Some(head) = clear.windows(4).take(MAX_HEAD).position(|window| window == b"\r\n\r\n") else {
        return if clear.len() > MAX_HEAD { Err(bad()) } else { Ok(None) };
    };
    let text = String::from_utf8_lossy(&clear[..head]).into_owned();
    let header = |name: &str| text.lines().filter_map(|line| line.split_once(':')).find(|(key, _)| key.trim().eq_ignore_ascii_case(name)).map(|(_, value)| value.trim());
    let length = header("Content-Length").map_or(Ok(0), str::parse::<usize>).map_err(|_| bad())?;
    if length > MAX_BODY {
        return Err(bad());
    }
    let end = head + 4 + length;
    if clear.len() < end {
        return Ok(None);
    }
    let fields = Plist::from_bytes(&clear[head + 4..end]).map(|body| body.keys()).unwrap_or_default();
    let request = text.lines().next().unwrap_or_default();
    let event = Event { sequence: header("CSeq").and_then(|value| value.parse().ok()).unwrap_or(0), summary: format!("{request} ({fields})") };
    clear.drain(..end);
    Ok(Some(event))
}

#[cfg(test)]
#[path = "airplay2_events_tests.rs"]
mod tests;
