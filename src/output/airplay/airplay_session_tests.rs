use super::super::airplay_alac::tests::decode_stereo;
use super::super::airplay_failure::AirplayFailure;
use super::super::airplay_output::AirplayTarget;
use super::*;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::output::{AudioOutput, OutputOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};

struct Request {
    method: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

struct Packet {
    sequence: u16,
    timestamp: u32,
    marker: bool,
    samples: Vec<i16>,
}

/// Réaction du faux appareil quand on lui demande son volume.
#[derive(Clone, Copy, PartialEq)]
enum OnVolume {
    Gives(&'static str),
    Refuses,
    Ignores,
}

/// Faux appareil AirPlay : RTSP sur TCP, audio sur UDP, trames ALAC relues.
pub(crate) struct FakeDevice {
    pub(crate) device: AirplayDevice,
    requests: Arc<Mutex<Vec<Request>>>,
    packets: Arc<Mutex<Vec<Packet>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for FakeDevice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl FakeDevice {
    /// `hang_up` : la connexion est coupée une fois la session ouverte.
    pub(crate) fn start(hang_up: bool) -> Self {
        Self::with_volume(hang_up, OnVolume::Gives("volume: -15.000000\r\n"))
    }

    fn with_volume(hang_up: bool, on_volume: OnVolume) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let audio = UdpSocket::bind("127.0.0.1:0").unwrap();
        audio.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let control = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (audio_port, control_port) = (audio.local_addr().unwrap().port(), control.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let packets = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let device = AirplayDevice {
            id: "fake".into(),
            name: "Enceinte d'essai".into(),
            model: "AirPort4,107".into(),
            ip: Ipv4Addr::LOCALHOST,
            port: listener.local_addr().unwrap().port(),
            encryption: AirplayEncryption::None,
            display: AirplayDisplay { text: true, artwork: true, progress: true },
        };

        let log = Arc::clone(&requests);
        let serve = move |stream: std::net::TcpStream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut out = stream;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let method = line.split_whitespace().next().unwrap_or("").to_string();
                let mut headers = Vec::new();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let Some((key, value)) = header.trim_end().split_once(':') else { break };
                    headers.push((key.trim().to_string(), value.trim().to_string()));
                }
                let request = Request { method, headers, body: Vec::new() };
                let length = request.header("Content-Length").map_or(0, |value| value.parse().unwrap());
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let cseq = request.header("CSeq").unwrap_or("0").to_string();
                let extra = match request.method.as_str() {
                    "SETUP" => format!("Session: DEADBEEF;timeout=60\r\nTransport: RTP/AVP/UDP;unicast;mode=record;server_port={audio_port};control_port={control_port};timing_port={control_port}\r\n"),
                    "RECORD" => "Audio-Latency: 0\r\n".to_string(),
                    _ => String::new(),
                };
                let method = request.method.clone();
                log.lock().unwrap().push(Request { body, ..request });
                let (status, answer) = match on_volume {
                    _ if method != "GET_PARAMETER" => ("200 OK", ""),
                    OnVolume::Gives(answer) => ("200 OK", answer),
                    OnVolume::Refuses => ("501 Not Implemented", ""),
                    OnVolume::Ignores => continue,
                };
                if out.write_all(format!("RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{extra}Content-Length: {}\r\n\r\n{answer}", answer.len()).as_bytes()).is_err() {
                    return;
                }
                if hang_up && method == "GET_PARAMETER" {
                    let _ = out.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
        };
        std::thread::spawn(move || {
            // Une question restée sans réponse amène une seconde connexion.
            for stream in listener.incoming().take(if on_volume == OnVolume::Ignores { 2 } else { 1 }) {
                serve(stream.unwrap());
            }
        });

        let (received, stopped) = (Arc::clone(&packets), Arc::clone(&stop));
        std::thread::spawn(move || {
            let _control = control;
            let mut buffer = [0u8; 2048];
            while !stopped.load(Ordering::Acquire) {
                let Ok(count) = audio.recv(&mut buffer) else { continue };
                let packet = &buffer[..count];
                received.lock().unwrap().push(Packet {
                    sequence: u16::from_be_bytes([packet[2], packet[3]]),
                    timestamp: u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
                    marker: packet[1] & 0x80 != 0,
                    samples: decode_stereo(&packet[12..]),
                });
            }
        });
        Self { device, requests, packets, stop }
    }

    fn methods(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|request| request.method.clone()).collect()
    }

    fn count(&self, method: &str) -> usize {
        self.methods().iter().filter(|name| *name == method).count()
    }

    pub(crate) fn packet_count(&self) -> usize {
        self.packets.lock().unwrap().len()
    }
}

pub(crate) fn wait_for(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    condition()
}

pub(crate) fn spec(channels: u16, format: SampleFormat) -> AudioSpec {
    AudioSpec { sample_rate: SAMPLE_RATE, channels, format }
}

pub(crate) fn write_int(output: &mut dyn AudioOutput, planes: &[Vec<i32>]) {
    let block = AudioBlock { spec: spec(planes.len() as u16, SampleFormat::Int { bits: 16 }), frames: planes[0].len(), planes: AudioPlanes::Int(planes) };
    let mut offset = 0;
    while offset < block.frames {
        offset += output.write(&block, offset).unwrap();
    }
}

pub(crate) fn ramp(frames: usize) -> Vec<Vec<i32>> {
    let left: Vec<i32> = (0..frames as i32).map(|index| (index * 37 % 60_000) - 30_000).collect();
    let right = left.iter().map(|value| -value - 1).collect();
    vec![left, right]
}

#[test]
fn refuses_what_airplay_cannot_carry() {
    let device = AirplayDevice {
        id: String::new(),
        name: String::new(),
        model: String::new(),
        ip: Ipv4Addr::LOCALHOST,
        port: 9,
        encryption: AirplayEncryption::None,
        display: AirplayDisplay::default(),
    };
    let target = AirplayTarget::new(device);
    let options = OutputOptions::default();
    for spec in [AudioSpec { sample_rate: 48_000, ..spec(2, SampleFormat::Float) }, spec(6, SampleFormat::Float), AudioSpec { sample_rate: 2_822_400, ..spec(2, SampleFormat::Dsd) }] {
        let error = target.open(spec, &options).err().expect("format refusé");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}

#[test]
fn streams_exactly_what_the_output_wrote() {
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let mut output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    assert!(output.deep_buffer());
    assert!(output.format().bit_perfect);
    let frames = FRAMES_PER_PACKET * 20 + 100;
    let planes = ramp(frames);
    write_int(output.as_mut(), &planes);
    output.drain().unwrap();
    assert_eq!(output.played_frames().unwrap(), frames as u64);
    assert_eq!(output.latency_frames().unwrap(), 0);
    drop(output);
    target.close();

    assert_eq!(fake.methods()[..4], ["OPTIONS", "ANNOUNCE", "SETUP", "RECORD"]);
    assert_eq!(fake.methods().last().map(String::as_str), Some("TEARDOWN"));
    let requests = fake.requests.lock().unwrap();
    assert_eq!(requests[3].header("Session"), Some("DEADBEEF"));
    assert!(String::from_utf8_lossy(&requests[1].body).contains("a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100"));
    drop(requests);

    let packets = fake.packets.lock().unwrap();
    let audio: Vec<&Packet> = packets.iter().take(frames.div_ceil(FRAMES_PER_PACKET)).collect();
    assert!(audio[0].marker && audio[1..].iter().all(|packet| !packet.marker));
    for pair in audio.windows(2) {
        assert_eq!(pair[1].sequence, pair[0].sequence.wrapping_add(1));
        assert_eq!(pair[1].timestamp, pair[0].timestamp.wrapping_add(FRAMES_PER_PACKET as u32));
    }
    let received: Vec<i16> = audio.iter().flat_map(|packet| packet.samples.iter().copied()).collect();
    let expected: Vec<i16> = (0..frames).flat_map(|frame| [planes[0][frame] as i16, planes[1][frame] as i16]).collect();
    assert_eq!(received[..expected.len()], expected[..]);
    assert!(received[expected.len()..].iter().all(|&sample| sample == 0), "fin complétée par du silence");
}

#[test]
fn mono_and_float_become_16_bit_stereo() {
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let mut output = target.open(spec(1, SampleFormat::Float), &OutputOptions::default()).unwrap();
    assert!(!output.format().bit_perfect);
    let values = [0.5f32, -0.5, 1.0, -1.0, 2.0, 0.0];
    let mut plane = vec![0.0f32; FRAMES_PER_PACKET];
    plane[..values.len()].copy_from_slice(&values);
    let planes = [plane];
    let block = AudioBlock { spec: spec(1, SampleFormat::Float), frames: FRAMES_PER_PACKET, planes: AudioPlanes::Float(&planes) };
    assert_eq!(output.write(&block, 0).unwrap(), FRAMES_PER_PACKET);
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 1));
    let first = fake.packets.lock().unwrap()[0].samples[..values.len() * 2].to_vec();
    assert_eq!(first, [16_384, 16_384, -16_384, -16_384, 32_767, 32_767, -32_768, -32_768, 32_767, 32_767, 0, 0]);
    drop(output);
    target.close();
}

#[test]
fn pause_and_flush_empty_the_device() {
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let mut output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 8));
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 4));

    output.pause().unwrap();
    assert!(wait_for(Duration::from_secs(3), || fake.count("FLUSH") == 1));
    assert_eq!(output.played_frames().unwrap(), 0);
    assert_eq!(output.latency_frames().unwrap(), 0);
    let flush_info = fake.requests.lock().unwrap().iter().find(|request| request.method == "FLUSH").and_then(|request| request.header("RTP-Info").map(str::to_string)).unwrap();
    let sent = fake.packet_count();

    // Reprise : nouvelle ligne de temps, au numéro annoncé par FLUSH, marquée.
    output.resume().unwrap();
    write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 4));
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() > sent));
    let packets = fake.packets.lock().unwrap();
    let resumed = &packets[sent];
    assert!(resumed.marker);
    assert_eq!(flush_info, format!("seq={};rtptime={}", resumed.sequence, resumed.timestamp));
    assert_eq!(resumed.samples[..4], [-30_000, 29_999, -29_963, 29_962]);
    drop(packets);

    output.flush().unwrap();
    assert!(wait_for(Duration::from_secs(3), || fake.count("FLUSH") == 2));
    assert_eq!(output.played_frames().unwrap(), 0);
    drop(output);
    target.close();
}

#[test]
fn now_playing_reaches_the_device() {
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    let artwork = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
    let info = NowPlaying { title: "Titre".into(), artist: Some("Artiste".into()), album: Some("Album".into()), artwork_jpeg: Some(artwork.clone()), duration_seconds: Some(200.0) };
    target.set_now_playing(info, 12.0);
    assert!(wait_for(Duration::from_secs(3), || fake.count("SET_PARAMETER") == 3));
    let requests = fake.requests.lock().unwrap();
    let body = |content_type: &str| requests.iter().find(|request| request.method == "SET_PARAMETER" && request.header("Content-Type") == Some(content_type)).map(|request| request.body.clone()).unwrap();
    let dmap = body("application/x-dmap-tagged");
    assert_eq!(&dmap[..4], b"mlit");
    for text in [&b"minm\0\0\0\x05Titre"[..], b"asar\0\0\0\x07Artiste", b"asal\0\0\0\x05Album"] {
        assert!(dmap.windows(text.len()).any(|window| window == text));
    }
    assert_eq!(body("image/jpeg"), artwork);
    let progress = String::from_utf8(body("text/parameters")).unwrap();
    let values: Vec<u32> = progress.trim().trim_start_matches("progress: ").split('/').map(|value| value.parse().unwrap()).collect();
    assert_eq!(values[1].wrapping_sub(values[0]), 12 * SAMPLE_RATE);
    assert_eq!(values[2].wrapping_sub(values[0]), 200 * SAMPLE_RATE);
    drop(requests);
    drop(output);
    target.close();
}

#[test]
fn the_volume_is_the_device_s_own() {
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    assert_eq!((target.volume(), target.set_volume(0.8)), (None, false), "inconnu avant l'ouverture");
    let output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    assert_eq!(target.volume(), Some(0.5));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fake.count("SET_PARAMETER"), 0, "l'appareil garde son volume");

    assert!(target.set_volume(0.8));
    assert_eq!(target.volume(), Some(0.8));
    assert!(wait_for(Duration::from_secs(3), || fake.count("SET_PARAMETER") == 1));
    let sent = fake.requests.lock().unwrap().iter().find(|request| request.method == "SET_PARAMETER").map(|request| request.body.clone());
    assert_eq!(sent.as_deref(), Some(&b"volume: -6.000000\r\n"[..]));
    drop(output);
    target.close();
}

#[test]
fn a_device_that_hides_its_volume_still_plays() {
    for (on_volume, sessions) in [(OnVolume::Refuses, 1), (OnVolume::Gives(""), 1), (OnVolume::Ignores, 2)] {
        let fake = FakeDevice::with_volume(false, on_volume);
        let target = AirplayTarget::new(fake.device.clone());
        let mut output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
        assert_eq!((target.volume(), target.set_volume(0.8)), (None, false));
        write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 2));
        assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 2));
        assert_eq!((fake.count("RECORD"), fake.count("GET_PARAMETER")), (sessions, 1));
        drop(output);
        target.close();
    }
}

#[test]
fn the_session_carries_over_to_the_next_track() {
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let mut first = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    write_int(first.as_mut(), &ramp(FRAMES_PER_PACKET * 2));
    let mut second = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    // La sortie remplacée ne peut plus écrire.
    let planes = ramp(16);
    let block = AudioBlock { spec: spec(2, SampleFormat::Int { bits: 16 }), frames: 16, planes: AudioPlanes::Int(&planes) };
    assert_eq!(first.write(&block, 0).unwrap_err().kind(), io::ErrorKind::NotConnected);
    drop(first);
    write_int(second.as_mut(), &ramp(FRAMES_PER_PACKET * 2));
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 2));
    assert_eq!(fake.count("ANNOUNCE"), 1, "une seule session");
    drop(second);
    target.close();
    assert_eq!(fake.count("TEARDOWN"), 1);
}

#[test]
fn a_lost_device_fails_the_output() {
    let fake = FakeDevice::start(true);
    let target = AirplayTarget::new(fake.device.clone());
    let mut output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 2));
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 1));
    // Le vidage attend la réponse de l'appareil : la coupure se voit là.
    let started = Instant::now();
    output.pause().unwrap();
    let planes = ramp(16);
    let block = AudioBlock { spec: spec(2, SampleFormat::Int { bits: 16 }), frames: 16, planes: AudioPlanes::Int(&planes) };
    let mut result = Ok(0);
    assert!(wait_for(Duration::from_secs(8), || {
        result = output.write(&block, 0);
        result.is_err()
    }));
    assert!(started.elapsed() < Duration::from_secs(2), "coupure vue tard");
    let error = result.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    assert!(error.to_string().contains("Enceinte d'essai : FLUSH"), "{error}");
    assert_eq!(target.failure(), Some(AirplayFailure::Lost));
    drop(output);
    target.close();
}

/// Appareil qui répond `status` à toute requête.
fn refusing_device(status: u16) -> AirplayDevice {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else { return };
        let _ = stream.read(&mut [0u8; 2048]);
        let _ = stream.write_all(format!("RTSP/1.0 {status} No\r\nCSeq: 1\r\nContent-Length: 0\r\n\r\n").as_bytes());
        // Fermée par l'autre côté : la réponse n'est pas perdue.
        let _ = stream.read(&mut [0u8; 16]);
    });
    AirplayDevice {
        id: "refus".into(),
        name: "Enceinte prise".into(),
        model: String::new(),
        ip: Ipv4Addr::LOCALHOST,
        port,
        encryption: AirplayEncryption::None,
        display: AirplayDisplay::default(),
    }
}

#[test]
fn a_refused_session_says_why() {
    let opened = |device: AirplayDevice| {
        let target = AirplayTarget::new(device);
        assert_eq!(target.failure(), None);
        assert!(target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).is_err());
        target.failure()
    };
    for (status, failure) in [(453, AirplayFailure::Busy), (401, AirplayFailure::PasswordRequired), (500, AirplayFailure::Refused)] {
        assert_eq!(opened(refusing_device(status)), Some(failure), "{status}");
    }
    // Plus personne à cette adresse.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert_eq!(opened(AirplayDevice { port, ..refusing_device(200) }), Some(AirplayFailure::Unreachable));
}

#[test]
fn a_lost_device_is_seen_by_the_display_updates() {
    let fake = FakeDevice::start(true);
    let target = AirplayTarget::new(fake.device.clone());
    let mut output = target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default()).unwrap();
    write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 2));
    let started = Instant::now();
    let info = NowPlaying { title: "Titre".into(), duration_seconds: Some(60.0), ..NowPlaying::default() };
    target.set_now_playing(info, 3.0);
    let planes = ramp(16);
    let block = AudioBlock { spec: spec(2, SampleFormat::Int { bits: 16 }), frames: 16, planes: AudioPlanes::Int(&planes) };
    assert!(wait_for(Duration::from_secs(8), || output.write(&block, 0).is_err()));
    assert!(started.elapsed() < Duration::from_secs(2), "coupure vue tard");
    drop(output);
    target.close();
}

/// WAV 16 bits stéréo 44,1 kHz dans un dossier temporaire (effacé à la fin).
#[cfg(feature = "player")]
struct TempWav {
    directory: std::path::PathBuf,
    path: std::path::PathBuf,
    samples: Vec<i16>,
}

#[cfg(feature = "player")]
impl TempWav {
    fn new(name: &str, frames: usize) -> Self {
        let directory = std::env::temp_dir().join(format!("karbon-airplay-{name}-{}-{}", std::process::id(), random_u64()));
        std::fs::create_dir_all(&directory).unwrap();
        // Chaque trame est unique : on retrouve sa place dans le fichier.
        let samples: Vec<i16> = (0..frames as i32).flat_map(|index| [((index >> 5) * 2 - 15_000) as i16 | 1, ((index & 31) * 100 + 1) as i16]).collect();
        let data: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data");
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(&data);
        let path = directory.join("a.wav");
        std::fs::write(&path, file).unwrap();
        Self { directory, path, samples }
    }
}

#[cfg(feature = "player")]
impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[cfg(feature = "player")]
fn wait_event(events: &crate::player::EventSubscription, timeout: Duration, mut wanted: impl FnMut(&crate::player::PlayerEvent) -> bool) -> Vec<crate::player::PlayerEvent> {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Some(event) = events.next_timeout(Duration::from_millis(20)) {
            let found = wanted(&event);
            seen.push(event);
            if found {
                return seen;
            }
        }
    }
    panic!("événement attendu absent : {seen:?}");
}

#[cfg(feature = "player")]
#[test]
fn the_player_streams_a_file_bit_perfect() {
    use crate::player::{AudioPlayer, PlayerEvent, PlayerOptions};
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let wav = TempWav::new("play", SAMPLE_RATE as usize / 4);
    let player = AudioPlayer::with_output(PlayerOptions::default(), target.opener(), None).unwrap();
    let events = player.subscribe();
    player.play(&wav.path).unwrap();
    let seen = wait_event(&events, Duration::from_secs(10), |event| *event == PlayerEvent::QueueFinished);
    let hardware = seen.iter().find_map(|event| match event {
        PlayerEvent::TrackStarted { hardware, .. } => Some(hardware.clone()),
        _ => None,
    });
    let hardware = hardware.expect("piste démarrée");
    assert!(hardware.bit_perfect);
    assert_eq!(hardware.note.as_deref(), Some("AirPlay — Enceinte d'essai"));
    // La fin de file attend que l'appareil ait tout joué (latence comprise).
    let finished_at = Instant::now();
    drop(player);
    target.close();

    let received: Vec<i16> = fake.packets.lock().unwrap().iter().flat_map(|packet| packet.samples.iter().copied()).collect();
    let start = received.iter().position(|&sample| sample != 0).expect("du son");
    assert!(received.len() >= start + wav.samples.len());
    assert_eq!(received[start..start + wav.samples.len()], wav.samples[..]);
    assert!(finished_at.elapsed() < Duration::from_secs(3));
}

#[cfg(feature = "player")]
#[test]
fn pausing_the_player_flushes_the_device_and_resumes_where_heard() {
    use crate::player::{AudioPlayer, PlaybackState, PlayerOptions};
    let fake = FakeDevice::start(false);
    let target = AirplayTarget::new(fake.device.clone());
    let wav = TempWav::new("pause", SAMPLE_RATE as usize * 6);
    let player = AudioPlayer::with_output(PlayerOptions::default(), target.opener(), None).unwrap();
    player.play(&wav.path).unwrap();
    // Rien n'est entendu avant la latence de l'appareil (~1,75 s).
    assert!(wait_for(Duration::from_secs(8), || player.status().position_seconds > 0.4));
    let sent_before = fake.packet_count();
    player.pause().unwrap();
    assert!(wait_for(Duration::from_secs(3), || fake.count("FLUSH") == 1 && player.status().state == PlaybackState::Paused));
    let heard = player.status().position_seconds;
    assert!(heard > 0.3 && heard < 1.5, "position entendue {heard}");
    // Ce qui était envoyé d'avance (≈ 2 s) n'a pas été compté comme joué.
    assert!(sent_before as f64 * FRAMES_PER_PACKET as f64 / f64::from(SAMPLE_RATE) > heard + 1.0);

    let flushed = fake.packet_count();
    player.resume().unwrap();
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() > flushed + 40));
    let packets = fake.packets.lock().unwrap();
    let resumed = packets[flushed..].iter().position(|packet| packet.marker).expect("reprise marquée") + flushed;
    let samples: Vec<i16> = packets[resumed..].iter().flat_map(|packet| packet.samples.iter().copied()).collect();
    let first = samples.chunks(2).position(|pair| pair != [0, 0]).unwrap_or(0);
    // Une trame après le fondu d'entrée, retrouvée dans le fichier.
    let probe = first + 8_192;
    let pair = &samples[probe * 2..probe * 2 + 2];
    let frame = wav.samples.chunks(2).position(|chunk| chunk == pair).unwrap_or_else(|| panic!("son étranger : {pair:?}")) - 8_192;
    let resumed_at = frame as f64 / f64::from(SAMPLE_RATE);
    assert!((resumed_at - heard).abs() < 0.1, "reprise à {resumed_at} s au lieu de {heard} s");
    drop(packets);
    player.stop().unwrap();
    drop(player);
    target.close();
}
