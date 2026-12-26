use super::*;
use crate::player::{DsdOutput, KeepOutput, MultichannelDsd};
use crate::decoder::{AudioBlock, AudioPlanes, DecoderOptions, SampleFormat, TrackId, TrackRange, open_audio_decoder};
use crate::output::sample_converter::SampleConverter;
use crate::output::{AudioOutput, FallbackOutput, HardwareSample, OutputFallback, OutputState};
use crate::tags::{TagKey, WriteOptions, read_tags, write_tags};
use crate::source::codec::AudioCodec;
use std::path::Path;

/// Ce que la fausse sortie a reçu depuis son dernier vidage.
#[derive(Default)]
struct Recorded {
    opened: Vec<HardwareFormat>,
    /// Échantillons par canal, normalisés (entiers divisés par la pleine échelle : exacts).
    samples: Vec<Vec<f64>>,
    /// Octets DoP produits par le vrai convertisseur (sorties DoP).
    dop: Vec<u8>,
    flushes: usize,
    closes: usize,
}

/// Fausse carte : joue 20 fois plus vite que le temps réel, refuse les fréquences hors de
/// `rates` en exclusif strict, et le DSD si demandé. En DoP, les blocs passent par le vrai
/// convertisseur (marqueurs, silence 0x69).
struct MockOutput {
    format: HardwareFormat,
    state: OutputState,
    played: u64,
    recorded: Arc<Mutex<Recorded>>,
    dop: Option<SampleConverter>,
    /// Trames écrites pas encore entendues (appareil réseau) ; 0 : carte ordinaire.
    lag: u64,
}

impl AudioOutput for MockOutput {
    fn format(&self) -> &HardwareFormat {
        &self.format
    }
    fn state(&self) -> OutputState {
        self.state
    }
    fn set_dither(&mut self, _enabled: bool) {}
    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        let mut recorded = self.recorded.lock().unwrap();
        let channels = usize::from(block.spec.channels);
        let count = if let Some(converter) = &mut self.dop {
            let mut bytes = vec![0u8; 256 * 4 * channels];
            let (consumed, frames) = converter.convert(block, offset, &mut bytes)?;
            recorded.dop.extend_from_slice(&bytes[..frames * 4 * channels]);
            consumed
        } else {
            let count = (block.frames - offset).min(1024);
            recorded.samples.resize_with(channels, Vec::new);
            for channel in 0..channels {
                let target = &mut recorded.samples[channel];
                match block.planes {
                    AudioPlanes::Int(planes) => {
                        let bits = if let SampleFormat::Int { bits } = block.spec.format { bits } else { 32 };
                        let scale = (1u64 << (bits - 1)) as f64;
                        target.extend(planes[channel][offset..offset + count].iter().map(|&sample| f64::from(sample) / scale));
                    }
                    AudioPlanes::Float(planes) => target.extend(planes[channel][offset..offset + count].iter().map(|&sample| f64::from(sample))),
                    AudioPlanes::Dsd(_) => {}
                }
            }
            count
        };
        drop(recorded);
        let ratio = self.format.source_frames_per_hardware_frame();
        self.played += (count as u64).div_ceil(ratio);
        self.state = OutputState::Playing;
        std::thread::sleep(Duration::from_secs_f64(count as f64 / ratio as f64 / f64::from(self.format.sample_rate) / 20.0));
        Ok(count)
    }
    fn drain(&mut self) -> io::Result<()> {
        self.state = OutputState::Stopped;
        Ok(())
    }
    fn pause(&mut self) -> io::Result<()> {
        self.state = OutputState::Paused;
        Ok(())
    }
    fn resume(&mut self) -> io::Result<()> {
        self.state = OutputState::Playing;
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.played = 0;
        let mut recorded = self.recorded.lock().unwrap();
        recorded.samples.clear();
        recorded.dop.clear();
        recorded.flushes += 1;
        if let Some(converter) = &mut self.dop {
            converter.reset();
        }
        Ok(())
    }
    fn played_frames(&self) -> io::Result<u64> {
        Ok(self.played.saturating_sub(self.lag))
    }
    fn latency_frames(&self) -> io::Result<u64> {
        Ok(self.played.min(self.lag))
    }
    fn deep_buffer(&self) -> bool {
        self.lag > 0
    }
    fn close(&mut self) -> io::Result<()> {
        self.state = OutputState::Closed;
        self.recorded.lock().unwrap().closes += 1;
        Ok(())
    }
}

/// `dop` : DSD accepté en DoP ; sinon refusé.
fn mock(rates: Option<Vec<u32>>, dop: bool) -> (OutputOpener, Arc<Mutex<Recorded>>) {
    mock_with_lag(rates, dop, 0)
}

/// `lag` : trames écrites avant d'être entendues, comme un appareil AirPlay.
fn mock_with_lag(rates: Option<Vec<u32>>, dop: bool, lag: u64) -> (OutputOpener, Arc<Mutex<Recorded>>) {
    let recorded = Arc::new(Mutex::new(Recorded::default()));
    let shared = Arc::clone(&recorded);
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| -> io::Result<Box<dyn AudioOutput>> {
        let is_dsd = spec.format == SampleFormat::Dsd;
        if is_dsd && !dop {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "DSD refusé"));
        }
        if !is_dsd && options.strict_exclusive && rates.as_ref().is_some_and(|rates| !rates.contains(&spec.sample_rate)) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "fréquence refusée"));
        }
        let format = HardwareFormat {
            sample_rate: if is_dsd { spec.sample_rate / 16 } else { spec.sample_rate },
            channels: spec.channels,
            sample: HardwareSample::S32Le,
            valid_bits: if is_dsd { 24 } else { 32 },
            exclusive: options.exclusive,
            bit_perfect: true,
            dop: is_dsd,
            period_frames: 1024,
            buffer_frames: 4096,
            note: None,
        };
        let converter = if is_dsd { Some(SampleConverter::new(spec, &format)?) } else { None };
        shared.lock().unwrap().opened.push(format.clone());
        Ok(Box::new(MockOutput { format, state: OutputState::Stopped, played: 0, recorded: Arc::clone(&shared), dop: converter, lag }))
    });
    (opener, recorded)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("karbon-player-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// WAV 16 bits stéréo à 44,1 kHz : une rampe propre à chaque fichier, jamais nulle.
fn wav(directory: &Path, name: &str, frames: usize, seed: i32) -> PathBuf {
    let mut data = Vec::new();
    for index in 0..frames as i32 {
        for channel in 0..2 {
            let mut value = ((index * 37 + seed * 1000 + channel * 5000) % 30_000 - 15_000) as i16;
            if value == 0 {
                value = 1;
            }
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    let mut file = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data".to_vec();
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    let path = directory.join(name);
    std::fs::write(&path, file).unwrap();
    path
}

fn with_album(path: &Path, album: &str) {
    let mut tags = read_tags(path).unwrap();
    tags.set(TagKey::Album, album);
    write_tags(path, &tags, &WriteOptions::default()).unwrap();
}

/// Échantillons normalisés d'un fichier, par canal.
fn decoded(path: &Path) -> Vec<Vec<f64>> {
    let mut decoder = open_audio_decoder(path, DecoderOptions::default()).unwrap();
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend(block.int_plane(channel).unwrap().iter().map(|&sample| f64::from(sample) / 32_768.0));
        }
    }
    planes
}

fn concat(parts: &[Vec<Vec<f64>>]) -> Vec<Vec<f64>> {
    (0..parts[0].len()).map(|channel| parts.iter().flat_map(|part| part[channel].iter().copied()).collect()).collect()
}

/// Événements jusqu'à la fin de la file.
fn until_finished(events: &EventSubscription) -> Vec<PlayerEvent> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(event) = events.next_timeout(Duration::from_millis(50)) {
            let finished = event == PlayerEvent::QueueFinished;
            seen.push(event);
            if finished {
                return seen;
            }
        }
    }
    panic!("la file ne s'est pas terminée : {seen:?}");
}

fn wait_started(events: &EventSubscription) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(events.next_timeout(Duration::from_millis(20)), Some(PlayerEvent::TrackStarted { .. })) {
        assert!(Instant::now() < deadline, "aucune piste n'a commencé");
    }
}

/// Sortie fermée dès l'arrêt : les tests comptent les fermetures et lisent la fin du flux.
fn options() -> PlayerOptions {
    PlayerOptions { buffer_seconds: 2.0, keep_output_after_stop: KeepOutput::NEVER, ..PlayerOptions::default() }
}

fn started_paths(events: &[PlayerEvent]) -> Vec<(PathBuf, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            PlayerEvent::TrackStarted { path, gapless, .. } => Some((path.clone(), *gapless)),
            _ => None,
        })
        .collect()
}

#[test]
fn queue_is_played_gapless_and_bit_exact() {
    let directory = TempDir::new("gapless");
    let first = wav(&directory.0, "a.wav", 30_000, 1);
    let second = wav(&directory.0, "b.wav", 25_000, 2);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    let seen = until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1, "sortie ouverte une seule fois");
    assert_eq!(recorded.samples, concat(&[decoded(&first), decoded(&second)]), "flux continu et intact");
    assert_eq!(started_paths(&seen), [(first.clone(), false), (second.clone(), true)]);
    assert_eq!(seen.iter().filter(|event| matches!(event, PlayerEvent::TrackEnded { .. })).count(), 2);
}

#[test]
fn enqueue_right_after_play_keeps_the_queue() {
    let directory = TempDir::new("enqueue-after-play");
    let paths: Vec<PathBuf> = (0..3).map(|n| wav(&directory.0, &format!("{n}.wav"), 8_000, n + 1)).collect();
    let (opener, _recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let first = player.play(&paths[0]).unwrap();
    // Avant même que le thread de lecture ait traité l'ordre.
    assert_eq!(player.queue().current, Some(first));
    player.enqueue(&paths[1]).unwrap();
    player.enqueue(&paths[2]).unwrap();
    let seen = until_finished(&events);
    let started: Vec<PathBuf> = started_paths(&seen).into_iter().map(|(path, _)| path).collect();
    assert_eq!(started, paths, "les trois pistes, dans l'ordre");
}

#[test]
fn a_live_stream_plays_without_duration_and_ignores_seeking() {
    use crate::decoder::{StreamInput, StreamKind};
    let directory = TempDir::new("live");
    let file = wav(&directory.0, "radio.wav", 60_000, 3);
    let bytes = std::fs::read(&file).unwrap();
    let live_path = PathBuf::from("radio://en-cours");
    let wanted = live_path.clone();
    let sources: SourceProvider = Arc::new(move |path: &Path| {
        (path == wanted).then(|| Ok(StreamInput { reader: Box::new(std::io::Cursor::new(bytes.clone())), kind: StreamKind::Live, format: None }))
    });
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play(&live_path).unwrap();
    wait_started(&events);
    assert_eq!(player.status().duration_seconds, None, "pas de durée en direct");
    player.seek(0.5).unwrap();
    let seen = until_finished(&events);
    assert!(!seen.iter().any(|event| matches!(event, PlayerEvent::Error { .. })), "{seen:?}");
    assert!(started_paths(&seen).is_empty(), "déplacement ignoré : pas de nouveau départ");
    assert_eq!(recorded.lock().unwrap().samples, decoded(&file), "flux joué en entier, intact");
}

#[test]
fn player_handle_is_shareable() {
    fn shareable<T: Clone + Send + Sync + 'static>() {}
    shareable::<AudioPlayer>();
    fn sendable<T: Send + 'static>() {}
    sendable::<EventSubscription>();
}

#[test]
fn refused_rate_is_resampled_by_the_player() {
    let directory = TempDir::new("rate");
    let path = wav(&directory.0, "a.wav", 44_100, 3);
    let (opener, recorded) = mock(Some(vec![48_000]), true);
    let mut options = options();
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    let seen = until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert!(recorded.opened.iter().all(|format| format.sample_rate == 48_000));
    let frames = recorded.samples.first().map_or(0, Vec::len);
    assert!(frames.abs_diff(48_000) <= 64, "{frames} trames à 48 kHz");
    assert!(seen.iter().any(|event| matches!(event, PlayerEvent::TrackStarted { hardware, .. } if hardware.sample_rate == 48_000)));
}

#[test]
fn a_fixed_rate_output_gets_resampled_sound_without_exclusive_mode() {
    // Sortie à fréquence imposée (AirPlay : 44,1 kHz seulement), en partagé.
    let directory = TempDir::new("fixed");
    let path = wav(&directory.0, "a.wav", 44_100, 3);
    let (inner, recorded) = mock(None, true);
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| {
        if spec.sample_rate != 48_000 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "48 kHz seulement"));
        }
        inner(spec, options)
    });
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert!(!recorded.opened.is_empty() && recorded.opened.iter().all(|format| format.sample_rate == 48_000));
    let frames = recorded.samples.first().map_or(0, Vec::len);
    assert!(frames.abs_diff(48_000) <= 64, "{frames} trames à 48 kHz");
}

#[test]
fn volume_and_replay_gain_scale_the_signal() {
    let directory = TempDir::new("gain");
    let path = wav(&directory.0, "a.wav", 20_000, 4);
    let reference = decoded(&path);
    let check = |samples: &[Vec<f64>], factor: f64| {
        for (plane, expected) in samples.iter().zip(&reference) {
            assert_eq!(plane.len(), expected.len());
            for (index, (&value, &sample)) in plane.iter().zip(expected).enumerate() {
                assert!((value - sample * factor).abs() < 1e-4, "trame {index} : {value} au lieu de {}", sample * factor);
            }
        }
    };

    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { volume: 0.5, ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    check(&recorded.lock().unwrap().samples, 0.5);

    // ReplayGain de piste à −6,02 dB (moitié), écrit dans le fichier.
    let mut tags = read_tags(&path).unwrap();
    tags.set(TagKey::ReplayGainTrackGain, "-6.0206 dB");
    write_tags(&path, &tags, &WriteOptions::default()).unwrap();
    let (opener, recorded) = mock(None, true);
    let replay_gain = ReplayGainSettings { mode: super::super::ReplayGainMode::Track, ..ReplayGainSettings::default() };
    let player = AudioPlayer::with_opener(PlayerOptions { replay_gain, ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    check(&recorded.lock().unwrap().samples, 0.5);
}

/// Après un déplacement : fondu d'entrée de 5 ms, puis l'audio exact.
fn check_resumed_at(samples: &[Vec<f64>], reference: &[Vec<f64>], from: usize) {
    let fade = 44_100 * 5 / 1000;
    for (plane, expected) in samples.iter().zip(reference) {
        assert_eq!(plane.len(), expected.len() - from, "longueur après le déplacement");
        for (index, (&value, &sample)) in plane.iter().zip(&expected[from..]).enumerate() {
            if index < fade {
                assert!(value.abs() <= sample.abs() + 1e-6, "fondu d'entrée à la trame {index}");
            } else {
                assert_eq!(value, sample, "trame {index} après le fondu");
            }
        }
    }
}

#[test]
fn seek_restarts_the_heard_track_at_the_position() {
    let directory = TempDir::new("seek");
    let path = wav(&directory.0, "a.wav", 88_200, 5);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    player.seek(1.0).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert!(recorded.flushes >= 1);
    check_resumed_at(&recorded.samples, &decoded(&path), 44_100);
}

/// Sources servies depuis la mémoire, en lecture progressive ; note chaque ouverture.
fn counted_sources(paths: &[&Path]) -> (SourceProvider, Arc<Mutex<Vec<PathBuf>>>) {
    use crate::decoder::{StreamInput, StreamKind};
    let files: Vec<(PathBuf, Vec<u8>)> = paths.iter().map(|path| (path.to_path_buf(), std::fs::read(path).unwrap())).collect();
    let opened = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&opened);
    let sources: SourceProvider = Arc::new(move |path: &Path| {
        let (_, bytes) = files.iter().find(|(known, _)| known == path)?;
        log.lock().unwrap().push(path.to_path_buf());
        let len = Some(bytes.len() as u64);
        Some(Ok(StreamInput { reader: Box::new(std::io::Cursor::new(bytes.clone())), kind: StreamKind::Progressive { len }, format: None }))
    });
    (sources, opened)
}

#[test]
fn a_next_track_that_failed_early_is_tried_again() {
    let directory = TempDir::new("next-retry");
    let first = wav(&directory.0, "a.wav", 44_100, 1);
    let second = wav(&directory.0, "b.wav", 22_050, 2);
    let (served, opened) = counted_sources(&[&first, &second]);
    let (failing, attempts) = (second.clone(), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
    let counted = Arc::clone(&attempts);
    // Stockage endormi : la première ouverture de la suivante échoue.
    let sources: SourceProvider = Arc::new(move |path: &Path| {
        if path == failing && counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return Some(Err(io::Error::new(io::ErrorKind::NotFound, "stockage endormi")));
        }
        served(path)
    });
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    let events = until_finished(&events);
    assert_eq!(started_paths(&events), [(first.clone(), false), (second.clone(), true)], "enchaînée sans blanc");
    assert!(!events.iter().any(|event| matches!(event, PlayerEvent::Error { .. })));
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(opened.lock().unwrap().len(), 2);
    assert_eq!(recorded.lock().unwrap().samples, concat(&[decoded(&first), decoded(&second)]));
}

#[test]
fn seeking_reuses_the_open_track() {
    let directory = TempDir::new("reuse");
    let path = wav(&directory.0, "a.wav", 44_100 * 4, 9);
    let (sources, opened) = counted_sources(&[&path]);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    player.seek(3.0).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    player.seek(1.0).unwrap();
    until_finished(&events);
    assert_eq!(opened.lock().unwrap().len(), 1, "fichier ouvert une seule fois");
    check_resumed_at(&recorded.lock().unwrap().samples, &decoded(&path), 44_100);
}

#[test]
fn seeking_back_after_the_next_track_was_opened_reopens_nothing() {
    let directory = TempDir::new("reuse-back");
    let first = wav(&directory.0, "a.wav", 44_100, 10);
    let second = wav(&directory.0, "b.wav", 30_000, 11);
    let (sources, opened) = counted_sources(&[&first, &second]);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    wait_started(&events);
    // Le décodage a déjà passé la première (2 s d'avance) : on y revient.
    player.seek(0.5).unwrap();
    until_finished(&events);
    let opened = opened.lock().unwrap();
    assert_eq!(opened.iter().filter(|path| **path == first).count(), 1, "{opened:?}");
    assert_eq!(opened.iter().filter(|path| **path == second).count(), 1, "{opened:?}");
    check_resumed_at(&recorded.lock().unwrap().samples, &concat(&[decoded(&first), decoded(&second)]), 22_050);
}

/// Sortie qui cesse de répondre après `budget` trames écrites (DAC débranché).
struct FailingOutput {
    inner: Box<dyn AudioOutput>,
    budget: usize,
}

impl AudioOutput for FailingOutput {
    fn format(&self) -> &HardwareFormat {
        self.inner.format()
    }
    fn state(&self) -> OutputState {
        self.inner.state()
    }
    fn set_dither(&mut self, enabled: bool) {
        self.inner.set_dither(enabled);
    }
    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        if self.budget == 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "périphérique retiré"));
        }
        let written = self.inner.write(block, offset)?.min(self.budget);
        self.budget -= written;
        Ok(written)
    }
    fn drain(&mut self) -> io::Result<()> {
        self.inner.drain()
    }
    fn pause(&mut self) -> io::Result<()> {
        self.inner.pause()
    }
    fn resume(&mut self) -> io::Result<()> {
        self.inner.resume()
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
    fn played_frames(&self) -> io::Result<u64> {
        self.inner.played_frames()
    }
    fn latency_frames(&self) -> io::Result<u64> {
        self.inner.latency_frames()
    }
    fn close(&mut self) -> io::Result<()> {
        self.inner.close()
    }
}

/// Les `failing` premières sorties ouvertes lâchent après `budget` trames.
fn failing_opener(failing: usize, budget: usize) -> (OutputOpener, Arc<Mutex<Recorded>>) {
    let (inner, recorded) = mock(None, true);
    let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| {
        let output = inner(spec, options)?;
        if opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < failing {
            return Ok(Box::new(FailingOutput { inner: output, budget }) as Box<dyn AudioOutput>);
        }
        Ok(output)
    });
    (opener, recorded)
}

#[test]
fn a_lost_output_is_reopened_and_playback_goes_on() {
    let directory = TempDir::new("lost");
    let path = wav(&directory.0, "a.wav", 88_200, 12);
    let (opener, recorded) = failing_opener(1, 44_100);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    let seen = until_finished(&events);
    assert!(seen.iter().any(|event| matches!(event, PlayerEvent::OutputLost { message } if message.contains("retiré"))), "{seen:?}");
    assert!(!seen.iter().any(|event| matches!(event, PlayerEvent::Error { .. })), "{seen:?}");
    assert_eq!(started_paths(&seen).len(), 1, "reprise sans nouvelle annonce : {seen:?}");
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 2);
    // Avant la panne, puis la suite depuis la position entendue (jamais moins que la piste).
    let frames = recorded.samples[0].len();
    assert!((88_200..88_200 + 44_100).contains(&frames), "{frames} trames");
}

#[test]
fn an_output_that_keeps_failing_ends_in_an_error() {
    let directory = TempDir::new("lost-again");
    let path = wav(&directory.0, "a.wav", 88_200, 13);
    let (opener, recorded) = failing_opener(usize::MAX, 4_096);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while !seen.iter().any(|event| matches!(event, PlayerEvent::Error { .. })) {
        assert!(Instant::now() < deadline, "{seen:?}");
        if let Some(event) = events.next_timeout(Duration::from_millis(20)) {
            seen.push(event);
        }
    }
    assert_eq!(seen.iter().filter(|event| matches!(event, PlayerEvent::OutputLost { .. })).count(), 3);
    assert_eq!(recorded.lock().unwrap().opened.len(), 4);
}

#[test]
fn the_status_describes_the_chain_and_an_estimated_duration() {
    let directory = TempDir::new("chain");
    let path = wav(&directory.0, "a.wav", 44_100, 14);
    let (opener, _) = mock(Some(vec![48_000]), true);
    let mut options = options();
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    let status = player.status();
    let chain = status.chain.expect("chaîne publiée");
    assert_eq!(chain.codec, Some(AudioCodec::Pcm));
    assert_eq!(chain.decoded, AudioSpec { sample_rate: 44_100, channels: 2, format: SampleFormat::Int { bits: 16 } });
    assert_eq!(chain.resampled_from, Some(44_100));
    assert_eq!(status.source.map(|spec| spec.sample_rate), Some(48_000));
    assert!(!chain.downmixed && chain.dsd_to_pcm.is_none() && chain.replay_gain_db.is_none());
    assert_eq!(chain.fallback, Some(OutputFallback::FormatRefused), "fréquence refusée en exclusif");
    until_finished(&events);

    // MP3 sans en-tête Xing : durée estimée d'après la taille et le débit.
    let mp3 = directory.0.join("b.mp3");
    let frame: Vec<u8> = [0xFF, 0xFB, 0x94, 0x00].into_iter().chain(std::iter::repeat_n(0, 380)).collect();
    std::fs::write(&mp3, frame.repeat(200)).unwrap();
    player.play(&mp3).unwrap();
    wait_started(&events);
    let status = player.status();
    assert_eq!(status.chain.and_then(|chain| chain.codec), Some(AudioCodec::Mp3));
    let duration = status.duration_seconds.expect("durée estimée");
    assert!((duration - 200.0 * 1152.0 / 48_000.0).abs() < 0.05, "{duration}");
}

#[test]
fn seek_sent_right_after_play_is_applied() {
    let directory = TempDir::new("early-seek");
    let path = wav(&directory.0, "a.wav", 88_200, 7);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    player.seek(1.0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen).len(), 1, "piste annoncée une fois : {seen:?}");
    check_resumed_at(&recorded.lock().unwrap().samples, &decoded(&path), 44_100);
}

#[test]
fn pcm_pause_fades_out_and_back_without_losing_samples() {
    let directory = TempDir::new("pause");
    let path = wav(&directory.0, "a.wav", 88_200, 8);
    let reference = decoded(&path);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    std::thread::sleep(Duration::from_millis(30));
    player.pause().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(player.status().state, PlaybackState::Paused);
    player.resume().unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    // Silence de la pause écarté : chaque échantillon une fois, dans l'ordre ; seuls ceux
    // des deux fondus (5 ms chacun) sont atténués.
    let audio: Vec<f64> = recorded.samples[0].iter().copied().filter(|&value| value != 0.0).collect();
    let fade = 44_100 * 5 / 1000;
    assert!(audio.len().abs_diff(reference[0].len()) <= 2, "{} au lieu de {}", audio.len(), reference[0].len());
    let changed = audio.iter().zip(&reference[0]).filter(|(value, sample)| value != sample).count();
    assert!(changed <= 2 * fade + 2, "{changed} échantillons modifiés");
    assert!(recorded.samples[0].contains(&0.0), "silence pendant la pause");
}

#[test]
fn deep_buffer_pause_resumes_from_what_was_heard() {
    let directory = TempDir::new("deep-pause");
    let path = wav(&directory.0, "a.wav", 88_200, 9);
    let reference = decoded(&path);
    // Appareil qui joue 0,5 s après réception.
    let (opener, recorded) = mock_with_lag(None, true, 22_050);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    std::thread::sleep(Duration::from_millis(40));
    let started = Instant::now();
    player.pause().unwrap();
    while player.status().state != PlaybackState::Paused {
        assert!(started.elapsed() < Duration::from_millis(200), "la pause attend que le tampon soit joué");
        std::thread::sleep(Duration::from_millis(1));
    }
    let heard = player.status().position_seconds;
    assert!(recorded.lock().unwrap().flushes >= 1, "tampon vidé aussitôt");
    // Déplacement pendant la pause : la reprise partira de là.
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(player.status().position_seconds, heard, "position figée pendant la pause");
    player.seek(1.25).unwrap();
    while player.status().position_seconds != 1.25 {
        assert!(started.elapsed() < Duration::from_secs(2), "déplacement en pause ignoré");
        std::thread::sleep(Duration::from_millis(1));
    }
    player.resume().unwrap();
    let seen = until_finished(&events);
    assert!(started_paths(&seen).is_empty(), "reprise sans nouvelle annonce : {seen:?}");
    check_resumed_at(&recorded.lock().unwrap().samples, &reference, 55_125);
}

#[test]
fn deep_buffer_pause_then_resume_keeps_the_heard_position() {
    let directory = TempDir::new("deep-resume");
    let path = wav(&directory.0, "a.wav", 88_200, 10);
    let (opener, recorded) = mock_with_lag(None, true, 22_050);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    std::thread::sleep(Duration::from_millis(40));
    player.pause().unwrap();
    while player.status().state != PlaybackState::Paused {
        std::thread::sleep(Duration::from_millis(1));
    }
    let heard = (player.status().position_seconds * 44_100.0).round() as usize;
    assert!(heard > 0 && heard < 88_200, "position entendue {heard}");
    player.resume().unwrap();
    until_finished(&events);
    check_resumed_at(&recorded.lock().unwrap().samples, &decoded(&path), heard);
}

fn paused(player: &AudioPlayer) {
    let started = Instant::now();
    while player.status().state != PlaybackState::Paused {
        assert!(started.elapsed() < Duration::from_secs(2), "pause jamais prise");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Attend que la pause prolongée ait rendu la sortie.
fn released(recorded: &Arc<Mutex<Recorded>>) {
    let started = Instant::now();
    while recorded.lock().unwrap().closes == 0 {
        assert!(started.elapsed() < Duration::from_secs(2), "sortie jamais rendue");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn releasing(after: Duration) -> PlayerOptions {
    PlayerOptions { release_after_pause: Some(after), ..options() }
}

#[test]
fn a_long_pause_releases_the_output_and_resumes_where_it_was_heard() {
    let directory = TempDir::new("long-pause");
    let path = wav(&directory.0, "a.wav", 88_200, 21);
    let reference = decoded(&path);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(releasing(Duration::from_millis(30)), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    std::thread::sleep(Duration::from_millis(30));
    player.pause().unwrap();
    paused(&player);
    released(&recorded);
    assert_eq!(player.status().state, PlaybackState::Paused, "toujours en pause, sortie rendue");
    assert_eq!(recorded.lock().unwrap().opened.len(), 1);
    player.resume().unwrap();
    let seen = until_finished(&events);
    assert!(started_paths(&seen).is_empty(), "reprise sans nouvelle annonce : {seen:?}");
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 2, "sortie rouverte à la reprise");
    // Chaque échantillon une fois, dans l'ordre ; seuls ceux des deux fondus sont atténués.
    let audio: Vec<f64> = recorded.samples[0].iter().copied().filter(|&value| value != 0.0).collect();
    let fade = 44_100 * 5 / 1000;
    assert!(audio.len().abs_diff(reference[0].len()) <= 2, "{} au lieu de {}", audio.len(), reference[0].len());
    let changed = audio.iter().zip(&reference[0]).filter(|(value, sample)| value != sample).count();
    assert!(changed <= 2 * fade + 2, "{changed} échantillons modifiés");
}

#[test]
fn a_short_pause_keeps_the_output_open() {
    let directory = TempDir::new("short-pause");
    let path = wav(&directory.0, "a.wav", 88_200, 22);
    for options in [releasing(Duration::from_secs(10)), options()] {
        let (opener, recorded) = mock(None, true);
        let player = AudioPlayer::with_opener(options, opener).unwrap();
        let events = player.subscribe();
        player.play(&path).unwrap();
        wait_started(&events);
        player.pause().unwrap();
        paused(&player);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(recorded.lock().unwrap().closes, 0, "sortie gardée pendant la pause");
        player.resume().unwrap();
        until_finished(&events);
        assert_eq!(recorded.lock().unwrap().opened.len(), 1, "aucune réouverture");
    }
}

#[test]
fn a_seek_during_a_long_pause_resumes_from_there() {
    let directory = TempDir::new("long-pause-seek");
    let path = wav(&directory.0, "a.wav", 88_200, 23);
    let reference = decoded(&path);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(releasing(Duration::from_millis(30)), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    std::thread::sleep(Duration::from_millis(20));
    player.pause().unwrap();
    paused(&player);
    released(&recorded);
    player.seek(1.25).unwrap();
    let started = Instant::now();
    while player.status().position_seconds != 1.25 {
        assert!(started.elapsed() < Duration::from_secs(2), "déplacement en pause ignoré");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(player.status().state, PlaybackState::Paused);
    assert_eq!(recorded.lock().unwrap().opened.len(), 1, "le déplacement ne rouvre rien");
    player.resume().unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    let tail = reference[0].len() - 55_125;
    let heard: Vec<Vec<f64>> = recorded.samples.iter().map(|plane| plane[plane.len() - tail..].to_vec()).collect();
    check_resumed_at(&heard, &reference, 55_125);
}

#[test]
fn stopping_during_a_long_pause_reopens_nothing() {
    let directory = TempDir::new("long-pause-stop");
    let path = wav(&directory.0, "a.wav", 88_200, 24);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(releasing(Duration::from_millis(30)), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    player.pause().unwrap();
    paused(&player);
    released(&recorded);
    player.stop().unwrap();
    let started = Instant::now();
    while player.status().state != PlaybackState::Idle {
        assert!(started.elapsed() < Duration::from_secs(2), "arrêt ignoré");
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(recorded.lock().unwrap().opened.len(), 1, "rien de rouvert après l'arrêt");
}

#[test]
fn queue_navigation_and_edits() {
    let directory = TempDir::new("queue");
    let paths: Vec<PathBuf> = (0..4).map(|index| wav(&directory.0, &format!("{index}.wav"), 30_000, index + 10)).collect();
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let ids = player.play_all(&paths, 0).unwrap();
    wait_started(&events);
    // La piste 1, déjà décodée d'avance, est retirée : 0 puis 2 puis 3, sans blanc.
    assert!(player.remove(ids[1]).unwrap());
    let seen = until_finished(&events);
    let started: Vec<PathBuf> = started_paths(&seen).into_iter().map(|(path, _)| path).collect();
    assert_eq!(started, [paths[2].clone(), paths[3].clone()]);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.samples, concat(&[decoded(&paths[0]), decoded(&paths[2]), decoded(&paths[3])]));
    }
    assert_eq!(player.queue().items.iter().map(|item| item.id).collect::<Vec<_>>(), [ids[0], ids[2], ids[3]]);

    // Saut, suivante, précédente.
    player.jump(ids[2]).unwrap();
    wait_started(&events);
    assert_eq!(player.status().item, Some(ids[2]));
    player.next().unwrap();
    wait_started(&events);
    assert_eq!(player.status().item, Some(ids[3]));
    player.previous().unwrap();
    wait_started(&events);
    assert_eq!(player.status().item, Some(ids[2]));
    player.stop().unwrap();
}

#[test]
fn crossfade_mixes_between_albums_but_not_within_one() {
    let directory = TempDir::new("crossfade");
    let first = wav(&directory.0, "a.wav", 44_100, 20);
    let second = wav(&directory.0, "b.wav", 44_100, 21);
    with_album(&first, "Album A");
    with_album(&second, "Album B");
    let fade = 4_410; // 100 ms
    let crossfade = Some(CrossfadeSettings { duration_ms: 100, skip_same_album: true });
    let run = |options: PlayerOptions| {
        let (opener, recorded) = mock(None, true);
        let player = AudioPlayer::with_opener(options, opener).unwrap();
        let events = player.subscribe();
        player.play_all([&first, &second], 0).unwrap();
        until_finished(&events);
        recorded.lock().unwrap().samples.clone()
    };
    let samples = run(PlayerOptions { crossfade, ..options() });
    let (a, b) = (decoded(&first), decoded(&second));
    assert!(samples[0].len().abs_diff(88_200 - fade) <= 2, "{} trames au lieu de {}", samples[0].len(), 88_200 - fade);
    // Début de A et fin de B intacts (flottants exacts), mélange au milieu.
    // Fondu de la trame 39 690 (44 100 − 4 410) à la fin de A.
    let unmixed = 44_100 - fade;
    if let Some(index) = samples[0][..unmixed].iter().zip(&a[0][..unmixed]).position(|(value, wanted)| value != wanted) {
        panic!("début de A : écart à {index} : {} au lieu de {}", samples[0][index], a[0][index]);
    }
    // Progression nulle sur la première trame du fondu, puis B entre aussitôt.
    assert_ne!(samples[0][unmixed + 10], a[0][unmixed + 10], "mélange dès le début du fondu");
    let tail = samples[0].len() - unmixed;
    let expected_tail = &b[0][b[0].len() - unmixed..];
    if let Some(index) = samples[0][tail..].iter().zip(expected_tail).position(|(value, wanted)| value != wanted) {
        panic!("fin de B : écart à {index} : {} au lieu de {} (longueur {})", samples[0][tail + index], expected_tail[index], samples[0].len());
    }
    let middle = 44_100 - fade / 2;
    let mixed = a[0][middle] * std::f64::consts::FRAC_PI_4.cos() + b[0][fade / 2] * std::f64::consts::FRAC_PI_4.sin();
    assert!((samples[0][middle] - mixed).abs() < 1e-3, "mélange à mi-fondu : {} au lieu de {mixed}", samples[0][middle]);

    // Même album : enchaînement sans blanc, aucune trame perdue.
    with_album(&second, "Album A");
    let samples = run(PlayerOptions { crossfade, ..options() });
    assert_eq!(samples, concat(&[decoded(&first), decoded(&second)]));
}

/// DSF stéréo DSD64 de `blocks` blocs de 4096 octets par canal, d'un octet constant.
fn dsf(directory: &Path, name: &str, blocks: usize, byte: u8) -> PathBuf {
    let data_len = blocks * 2 * 4096;
    let mut file = b"DSD ".to_vec();
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&((28 + 52 + 12 + data_len) as u64).to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&52u64.to_le_bytes());
    for value in [1u32, 0, 2, 2, 2_822_400, 1] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&((blocks * 4096 * 8) as u64).to_le_bytes());
    file.extend_from_slice(&4096u32.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&((12 + data_len) as u64).to_le_bytes());
    file.extend(std::iter::repeat_n(byte, data_len));
    let path = directory.join(name);
    std::fs::write(&path, file).unwrap();
    path
}

#[test]
fn dop_stream_stays_continuous_across_tracks_and_pause() {
    let directory = TempDir::new("dop");
    let first = dsf(&directory.0, "a.dsf", 4, 0x0F);
    let second = dsf(&directory.0, "b.dsf", 4, 0x33);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    wait_started(&events);
    player.pause().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    player.resume().unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen), [(second.clone(), true)], "enchaînement DoP sans réouverture");
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1);
    // Trames DoP de 2 canaux × 4 octets (S32LE, 24 utiles en haut) : marqueur alterné partout.
    let frames: Vec<&[u8]> = recorded.dop.chunks(8).collect();
    for (index, pair) in frames.windows(2).enumerate() {
        let (marker, next) = (pair[0][3], pair[1][3]);
        assert!(matches!((marker, next), (0x05, 0xFA) | (0xFA, 0x05)), "marqueurs rompus à la trame {index} : {marker:02x} {next:02x}");
        assert_eq!(pair[0][3], pair[0][7], "même marqueur sur les deux canaux");
    }
    // Amorce : 100 ms de silence DoP (0x69) avant la musique.
    let preroll = frames.iter().take_while(|frame| frame[1] == 0x69 && frame[2] == 0x69).count();
    assert!(preroll >= 17_640 - 16, "amorce de {preroll} trames");
    // Toute la musique est là, dans l'ordre : silence (amorce, pause) écarté.
    let music: Vec<u8> = frames.iter().flat_map(|frame| [frame[2], frame[1]]).filter(|&byte| byte != 0x69).collect();
    let expected: Vec<u8> = std::iter::repeat_n(0x0Fu8.reverse_bits(), 4 * 4096).chain(std::iter::repeat_n(0x33u8.reverse_bits(), 4 * 4096)).collect();
    assert_eq!(music.len(), expected.len(), "octets DSD du canal gauche");
    assert_eq!(music, expected);
}

#[test]
fn sacd_tracks_play_from_the_image_gapless() {
    use crate::decoder::dst::dst_test_encoder::dst_test_signal;
    use crate::decoder::sacd::tests::{FRAME_BYTES, disc_image};
    let directory = TempDir::new("sacd");
    let planes = dst_test_signal(2, 6 * FRAME_BYTES, 7);
    let image = directory.0.join("disque.iso");
    std::fs::write(&image, disc_image(&[(&planes, false)])).unwrap();
    let track = |text: &str| TrackRef::new(&image, text.parse().unwrap());
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    // Piste 2 puis piste 1 : chacune bornée à sa plage, enchaînées sans réouverture.
    player.play_all([track("stereo/2"), track("stereo/1")], 0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen), [(image.clone(), false), (image.clone(), true)]);
    let queue = player.queue();
    assert_eq!(queue.items.iter().map(|item| item.track.to_string()).collect::<Vec<_>>(), ["stereo/2", "stereo/1"]);
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1);
    // SACD : DSD MSB en tête, comme le DoP ; la musique suit l'amorce de silence.
    let frames: Vec<&[u8]> = recorded.dop.chunks(8).collect();
    let split = 3 * FRAME_BYTES;
    let expected: Vec<u8> = planes[0][split..].iter().chain(&planes[0][..split]).copied().collect();
    let music: Vec<u8> = frames[frames.len() - expected.len() / 2..].iter().flat_map(|frame| [frame[2], frame[1]]).collect();
    assert_eq!(music, expected, "octets DSD du canal gauche");
}

#[test]
fn cue_ranges_play_gapless_and_bit_exact() {
    let directory = TempDir::new("cue");
    // 3 s à 44,1 kHz : 225 trames CUE, coupées en trois pistes.
    let album = wav(&directory.0, "album.wav", 132_300, 3);
    let tracks = [(0, Some(37)), (37, Some(150)), (150, None)].map(|(start, end)| TrackRef::with_range(&album, TrackRange::new(start, end)));
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all(tracks, 0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen), [(album.clone(), false), (album.clone(), true), (album.clone(), true)]);
    assert_eq!(player.queue().items[1].range, Some(TrackRange::new(37, Some(150))));
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1, "sortie ouverte une seule fois");
    assert_eq!(recorded.samples, decoded(&album), "pistes bout à bout identiques au fichier");
}

/// DSF stéréo DSD64 de `blocks` blocs de 4096 octets par canal, octets variés, jamais
/// celui du silence DSD (0x69 une fois remis MSB en tête) : le silence se repère.
fn dsf_pattern(directory: &Path, name: &str, blocks: usize) -> PathBuf {
    let path = dsf(directory, name, blocks, 0);
    let mut file = std::fs::read(&path).unwrap();
    let data = file.len() - blocks * 2 * 4096;
    for (index, byte) in file[data..].iter_mut().enumerate() {
        let value = (index * 7 + index / 251) as u8;
        *byte = if value.reverse_bits() == 0x69 { value + 1 } else { value };
    }
    std::fs::write(&path, file).unwrap();
    path
}

#[test]
fn cue_ranges_of_a_dsd_file_stay_native_in_dop() {
    let directory = TempDir::new("cue-dsd");
    let album = dsf_pattern(&directory.0, "album.dsf", 12);
    let tracks = [(0, Some(4)), (4, None)].map(|(start, end)| TrackRef::with_range(&album, TrackRange::new(start, end)));
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all(tracks, 0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen), [(album.clone(), false), (album.clone(), true)]);
    let mut decoder = open_audio_decoder(&album, DecoderOptions::default()).unwrap();
    let mut expected = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        expected.extend_from_slice(block.dsd_plane(0).unwrap());
    }
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1, "DoP ouvert une seule fois");
    let frames: Vec<&[u8]> = recorded.dop.chunks(8).collect();
    for (index, pair) in frames.windows(2).enumerate() {
        assert!(matches!((pair[0][3], pair[1][3]), (0x05, 0xFA) | (0xFA, 0x05)), "marqueurs rompus à la trame {index}");
    }
    // La musique suit l'amorce de silence : octets du canal gauche, MSB en tête.
    let music: Vec<u8> = frames[frames.len() - expected.len() / 2..].iter().flat_map(|frame| [frame[2], frame[1]]).collect();
    assert_eq!(music, expected, "octets DSD bout à bout identiques au fichier");
}

#[test]
fn dsd_output_pcm_never_tries_dop() {
    let directory = TempDir::new("dsd-output-pcm");
    let path = dsf(&directory.0, "a.dsf", 2, 0x69);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { dsd_output: DsdOutput::Pcm, ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    let chain = player.status().chain.unwrap();
    assert_eq!((chain.dsd_to_pcm, chain.fallback), (Some(176_400), None), "conversion demandée, pas un repli");
    assert_eq!(chain.dsd_filter_taps, Some(128));
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.iter().map(|format| (format.sample_rate, format.dop, format.exclusive)).collect::<Vec<_>>(), [(176_400, false, false)]);
    assert!(recorded.dop.is_empty());
}

#[test]
fn refused_dsd_is_converted_to_pcm() {
    let directory = TempDir::new("dsd-pcm");
    let path = dsf(&directory.0, "a.dsf", 2, 0x69);
    let (opener, recorded) = mock(None, false);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    assert_eq!(player.status().chain.and_then(|chain| chain.fallback), Some(OutputFallback::DopRefused));
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.iter().map(|format| format.sample_rate).collect::<Vec<_>>(), [176_400]);
    let frames = recorded.samples.first().map_or(0, Vec::len);
    // 8192 bits DSD64 par canal → 512 trames PCM à 176,4 kHz (± retard des filtres).
    assert!(frames > 300, "{frames} trames PCM");
}

#[test]
fn next_tracks_are_preloaded_within_the_budget() {
    use super::super::track_source::prepare_track;
    let directory = TempDir::new("preload");
    let path = wav(&directory.0, "a.wav", 10_000, 6);
    let size = std::fs::metadata(&path).unwrap().len();
    assert_eq!(prepare_track(&path, TrackId::WHOLE, None, size, 0, None).unwrap().preloaded, size, "dans le budget : en mémoire");
    assert_eq!(prepare_track(&path, TrackId::WHOLE, None, size - 1, 0, None).unwrap().preloaded, 0, "trop grand : lu depuis le disque");
    // Préchargé, le fichier peut disparaître du disque : la piste reste lisible en entier.
    let prepared = prepare_track(&path, TrackId::WHOLE, None, size, 0, None).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut decoder = prepared.decoder;
    let mut frames = 0;
    while let Some(block) = decoder.next_block().unwrap() {
        frames += block.frames;
    }
    assert_eq!(frames, 10_000);
}

/// Partage de Windows vers lui-même (`\\\\localhost\\C$`), compte administrateur : à lancer à la main.
#[cfg(windows)]
#[test]
#[ignore = "demande le partage administratif C$"]
fn tags_of_a_playing_network_file_can_be_rewritten() {
    let directory = TempDir::new("network-tags");
    let local = wav(&directory.0, "a.wav", 44_100 * 20, 51);
    let path = std::path::PathBuf::from(local.to_str().unwrap().replacen("C:", r"\\localhost\C$", 1));
    for load_network_files in [false, true] {
        let (opener, _) = mock(None, true);
        let player = AudioPlayer::with_opener(PlayerOptions { load_network_files, buffer_seconds: 0.5, ..options() }, opener).unwrap();
        let events = player.subscribe();
        player.play(&path).unwrap();
        wait_started(&events);
        std::thread::sleep(Duration::from_millis(500));
        let mut tags = crate::tags::read_tags(&path).unwrap();
        tags.set(crate::tags::TagKey::Title, "x".repeat(100_000));
        let written = crate::tags::write_tags(&path, &tags, &crate::tags::WriteOptions::default());
        println!("load_network_files={load_network_files} : {:?}", written.as_ref().map(|_| ()));
        assert_eq!(written.is_ok(), load_network_files);
    }
}

#[test]
fn events_reach_async_subscribers() {
    // Petit exécuteur : le futur est interrogé jusqu'à être prêt, réveillé par la diffusion.
    struct Wake(std::thread::Thread);
    impl std::task::Wake for Wake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let directory = TempDir::new("async");
    let path = wav(&directory.0, "a.wav", 4_000, 9);
    let (opener, _recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let mut subscription = player.subscribe();
    player.play(&path).unwrap();
    let waker = std::task::Waker::from(Arc::new(Wake(std::thread::current())));
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = Box::pin(subscription.next());
    let deadline = Instant::now() + Duration::from_secs(5);
    let event = loop {
        if let std::task::Poll::Ready(event) = std::future::Future::poll(future.as_mut(), &mut context) {
            break event;
        }
        assert!(Instant::now() < deadline);
        std::thread::park_timeout(Duration::from_millis(100));
    };
    assert!(matches!(event, Some(PlayerEvent::TrackStarted { .. })), "{event:?}");
}

/// WAV 16 bits stéréo à 44,1 kHz : sinusoïde de `frequency` Hz, demi-échelle.
fn sine_wav(directory: &Path, name: &str, frames: usize, frequency: f64) -> PathBuf {
    let mut data = Vec::new();
    for index in 0..frames {
        let value = (16_384.0 * (2.0 * std::f64::consts::PI * frequency * index as f64 / 44_100.0).sin()).round() as i16;
        for _ in 0..2 {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    let mut file = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data".to_vec();
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    let path = directory.join(name);
    std::fs::write(&path, file).unwrap();
    path
}

#[test]
fn equalizer_filters_the_output_and_neutral_stays_bit_exact() {
    use crate::dsp::{EqBand, EqPreset, Equalizer, EqualizerSettings};
    let directory = TempDir::new("equalizer");
    let path = wav(&directory.0, "a.wav", 20_000, 5);
    let reference = decoded(&path);

    let settings = EqualizerSettings::new(vec![EqBand::peak(2_000.0, 5.0, 1.0), EqBand::high_pass(40.0, 0.707).on_channels(&[1])]);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { equalizer: Some(settings.clone()), ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    let status = player.status();
    assert_eq!(status.equalizer.as_ref(), Some(&settings));
    assert!(status.equalizer_active);
    // Même calcul que l'égaliseur seul : le découpage en blocs ne change rien.
    let mut equalizer = Equalizer::new(&settings, 44_100, 2);
    let recorded_samples = recorded.lock().unwrap().samples.clone();
    for (channel, plane) in recorded_samples.iter().enumerate() {
        let mut expected: Vec<f32> = reference[channel].iter().map(|&sample| (sample * 32_768.0) as f32 * (1.0 / 32_768.0)).collect();
        equalizer.process(channel, &mut expected);
        let expected: Vec<f64> = expected.into_iter().map(f64::from).collect();
        assert_eq!(*plane, expected, "canal {channel}");
    }

    // Réglages neutres : rien ne change, bit-perfect.
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { equalizer: Some(EqualizerSettings::preset(EqPreset::Flat)), ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    assert!(!player.status().equalizer_active);
    assert_eq!(recorded.lock().unwrap().samples, reference);

    // Réglages invalides : refusés tout de suite.
    let invalid = EqualizerSettings::new(vec![EqBand::peak(1_000.0, 3.0, -1.0)]);
    assert_eq!(player.set_equalizer(Some(invalid.clone())).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    let (opener, _) = mock(None, true);
    assert!(AudioPlayer::with_opener(PlayerOptions { equalizer: Some(invalid), ..options() }, opener).is_err());
}

#[test]
fn equalizer_changes_are_heard_at_once_without_clicks() {
    use crate::dsp::{EqBand, EqualizerSettings};
    let directory = TempDir::new("equalizer-live");
    let path = sine_wav(&directory.0, "sine.wav", 44_100 * 4, 1_000.0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    // 4 s jouées en 200 ms (sortie 20 fois plus rapide) : coupure de 12 dB à 1 kHz puis retour.
    std::thread::sleep(Duration::from_millis(40));
    player.set_equalizer(Some(EqualizerSettings::new(vec![EqBand::peak(1_000.0, -12.0, 1.0)]))).unwrap();
    std::thread::sleep(Duration::from_millis(60));
    player.set_equalizer(None).unwrap();
    until_finished(&events);
    assert!(!player.status().equalizer_active);

    let recorded = recorded.lock().unwrap();
    let samples = &recorded.samples[0];
    assert_eq!(samples.len(), 44_100 * 4, "aucune trame perdue");
    // Sans fondu, le changement de filtre ferait un saut ; la pente d'une sinusoïde de
    // 1 kHz à demi-échelle est au plus 0,5 × 2π × 1000 / 44 100 ≈ 0,071 par trame.
    let steepest = samples.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f64::max);
    assert!(steepest < 0.08, "saut de {steepest}");
    // Niveau par fenêtres de 10 ms : la coupure a été entendue (≈ 0,25 × 0,5), puis le signal
    // est revenu intact.
    let levels: Vec<f64> = samples.chunks(441).map(|window| window.iter().fold(0.0, |peak: f64, &sample| peak.max(sample.abs()))).collect();
    assert!(levels.iter().any(|&level| (level - 0.125).abs() < 0.01), "coupure jamais entendue : {levels:?}");
    let original = decoded(&path);
    let tail = samples.len() - 4_410;
    assert_eq!(samples[tail..], original[0][tail..], "après le retour à None : bit-perfect");
}

#[test]
fn equalizer_leaves_dop_untouched() {
    use crate::dsp::{EqPreset, EqualizerSettings};
    let directory = TempDir::new("equalizer-dop");
    let path = dsf(&directory.0, "a.dsf", 4, 0x0F);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { equalizer: Some(EqualizerSettings::preset(EqPreset::Rock)), ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    assert!(!player.status().equalizer_active, "DSD : égaliseur contourné");
    let recorded = recorded.lock().unwrap();
    let music: Vec<u8> = recorded.dop.chunks(8).flat_map(|frame| [frame[2], frame[1]]).filter(|&byte| byte != 0x69).collect();
    assert_eq!(music, vec![0x0Fu8.reverse_bits(); 4 * 4096]);
}

/// Fréquence d'un son par ses passages à zéro (montants).
fn crossing_frequency(samples: &[f64], rate: f64) -> f64 {
    let crossings = samples.windows(2).filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0).count();
    crossings as f64 * rate / samples.len() as f64
}

#[test]
fn speed_keeps_the_pitch_and_moves_the_position_faster() {
    let directory = TempDir::new("speed");
    let first = sine_wav(&directory.0, "a.wav", 44_100 * 2, 1_000.0);
    let second = sine_wav(&directory.0, "b.wav", 44_100 * 2, 1_000.0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { speed: 2.0, ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    // Pendant la première piste : la position avance deux fois plus vite que la carte.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut checked = 0;
    while checked < 3 && Instant::now() < deadline {
        let status = player.status();
        if status.path.as_deref() == Some(first.as_path()) && status.played_hardware_frames > 4_410 && status.position_seconds < 1.5 {
            let heard = status.played_hardware_frames as f64 / 44_100.0;
            assert!((status.position_seconds - 2.0 * heard).abs() < 0.01, "position {} pour {heard} s entendues", status.position_seconds);
            checked += 1;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(checked, 3, "position jamais relevée");
    let seen = until_finished(&events);
    assert_eq!(player.status().speed, 2.0);
    assert_eq!(started_paths(&seen), [(first.clone(), false), (second.clone(), true)], "enchaînement sans blanc, sans annonce en trop");
    assert_eq!(seen.iter().filter(|event| matches!(event, PlayerEvent::TrackEnded { .. })).count(), 2);
    let recorded = recorded.lock().unwrap();
    let frames = recorded.samples[0].len();
    assert!(frames.abs_diff(44_100 * 2) < 4_410, "{frames} trames pour 4 s à vitesse 2");
    let frequency = crossing_frequency(&recorded.samples[0][4_410..frames - 4_410], 44_100.0);
    assert!((frequency - 1_000.0).abs() < 15.0, "hauteur gardée : {frequency} Hz");
}

#[test]
fn speed_changes_are_heard_at_once_and_normal_stays_bit_exact() {
    let directory = TempDir::new("speed-live");
    let path = sine_wav(&directory.0, "sine.wav", 44_100 * 4, 1_000.0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    // Vitesse 1,5 de 0,5 s à 2,5 s de la piste (repères pris sur la position entendue).
    let reach = |seconds: f64| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while player.status().position_seconds < seconds {
            assert!(Instant::now() < deadline, "position {seconds} s jamais atteinte");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    reach(0.5);
    player.set_speed(1.5).unwrap();
    reach(2.5);
    player.set_speed(1.0).unwrap();
    let seen = until_finished(&events);
    assert!(started_paths(&seen).is_empty(), "changement de vitesse : pas de nouveau départ ({seen:?})");
    assert_eq!(seen.iter().filter(|event| matches!(event, PlayerEvent::TrackEnded { .. })).count(), 1);
    assert_eq!(player.status().speed, 1.0);

    let recorded = recorded.lock().unwrap();
    let samples = &recorded.samples[0];
    // 2 s de piste jouées en 1,33 s : environ 29 000 trames de moins.
    assert!(samples.len() < 44_100 * 4 - 20_000, "{} trames : la vitesse n'a pas été entendue", samples.len());
    // Bascules sous fondu, raccords calés : pas de saut (pente maximale ≈ 0,071 par trame).
    let steepest = samples.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f64::max);
    assert!(steepest < 0.08, "saut de {steepest}");
    let original = decoded(&path);
    let tail = 4_410;
    assert_eq!(samples[samples.len() - tail..], original[0][original[0].len() - tail..], "vitesse normale : bit-perfect");
}

#[test]
fn speed_leaves_dop_untouched() {
    let directory = TempDir::new("speed-dop");
    let path = dsf(&directory.0, "a.dsf", 4, 0x0F);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { speed: 2.0, ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    let music: Vec<u8> = recorded.dop.chunks(8).flat_map(|frame| [frame[2], frame[1]]).filter(|&byte| byte != 0x69).collect();
    assert_eq!(music, vec![0x0Fu8.reverse_bits(); 4 * 4096]);
}

/// WAV 16 bits 5.1 (L R C LFE Ls Rs) à 44,1 kHz, chaque canal à un niveau constant.
fn wav_51(directory: &Path, levels: [i16; 6], frames: usize) -> PathBuf {
    let mut data = Vec::new();
    for _ in 0..frames {
        for level in levels {
            data.extend_from_slice(&level.to_le_bytes());
        }
    }
    // En-tête WAVE : PCM, 6 canaux, 44 100 Hz, 529 200 o/s, blocs de 12 octets, 16 bits
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(b"WAVEfmt ");
    for field in [16u32.to_le_bytes().to_vec(), 1u16.to_le_bytes().to_vec(), 6u16.to_le_bytes().to_vec(), 44_100u32.to_le_bytes().to_vec(), 529_200u32.to_le_bytes().to_vec(), 12u16.to_le_bytes().to_vec(), 16u16.to_le_bytes().to_vec()] {
        file.extend(field);
    }
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    let path = directory.join("surround.wav");
    std::fs::write(&path, file).unwrap();
    path
}

#[test]
fn surround_on_a_stereo_card_is_downmixed_bs775() {
    let directory = TempDir::new("downmix");
    let levels = [3_000i16, 6_000, 9_000, 30_000, 12_000, 15_000];
    let path = wav_51(&directory.0, levels, 20_000);
    let (inner, recorded) = mock(None, true);
    // Carte stéréo : plus de deux canaux sont refusés
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| {
        if spec.channels > 2 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "deux canaux au plus"));
        }
        inner(spec, options)
    });
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);

    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.last().map(|format| format.channels), Some(2));
    assert_eq!(recorded.samples.len(), 2);
    let level = |index: usize| f64::from(levels[index]) / 32_768.0;
    let k = std::f64::consts::FRAC_1_SQRT_2;
    let norm = 1.0 + 2.0 * k;
    let left = (level(0) + k * level(2) + k * level(4)) / norm;
    let right = (level(1) + k * level(2) + k * level(5)) / norm;
    let middle = recorded.samples[0].len() / 2;
    assert!((recorded.samples[0][middle] - left).abs() < 1e-4, "{} ≠ {left}", recorded.samples[0][middle]);
    assert!((recorded.samples[1][middle] - right).abs() < 1e-4, "{} ≠ {right}", recorded.samples[1][middle]);
}

/// WAV 16 bits à 44,1 kHz de `channels` canaux : une rampe propre à chaque canal.
fn wav_channels(directory: &Path, name: &str, channels: u16, frames: usize) -> PathBuf {
    wav_pcm(directory, name, channels, 44_100, 16, frames)
}

/// Valeur de la rampe de `wav_pcm` (pleine échelle de `bits`).
fn ramp(index: usize, channel: u16, bits: u16) -> i32 {
    ((index as i32 * 41 + i32::from(channel) * 7000) % 30_000 - 15_000) << (bits - 16)
}

/// WAV entier de 16 ou 24 bits, rampe `ramp` sur chaque canal.
fn wav_pcm(directory: &Path, name: &str, channels: u16, rate: u32, bits: u16, frames: usize) -> PathBuf {
    let bytes = usize::from(bits / 8);
    let mut data = Vec::new();
    for index in 0..frames {
        for channel in 0..channels {
            data.extend_from_slice(&ramp(index, channel, bits).to_le_bytes()[..bytes]);
        }
    }
    let block = channels * bits / 8;
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&channels.to_le_bytes());
    file.extend_from_slice(&rate.to_le_bytes());
    file.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    file.extend_from_slice(&block.to_le_bytes());
    file.extend_from_slice(&bits.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    let path = directory.join(name);
    std::fs::write(&path, file).unwrap();
    path
}

/// Sortie qui n'ouvre que les nombres de canaux `accepted` (refus `Unsupported`).
fn channel_opener(accepted: &'static [u16]) -> (OutputOpener, Arc<Mutex<Recorded>>) {
    let (inner, recorded) = mock(None, true);
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| {
        if !accepted.contains(&spec.channels) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "nombre de canaux refusé"));
        }
        inner(spec, options)
    });
    (opener, recorded)
}

#[test]
fn mono_on_a_stereo_only_card_is_duplicated_bit_exact() {
    let directory = TempDir::new("mono");
    let path = wav_channels(&directory.0, "mono.wav", 1, 20_000);
    let (opener, recorded) = channel_opener(&[2]);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    let chain = player.status().chain.expect("chaîne publiée");
    assert_eq!(chain.expanded_to, Some(2));
    until_finished(&events);

    let recorded = recorded.lock().unwrap();
    let format = recorded.opened.last().unwrap();
    assert_eq!(format.channels, 2);
    let mono = decoded(&path).remove(0);
    assert_eq!(recorded.samples, vec![mono.clone(), mono], "le mono, à l'identique sur les deux canaux");
}

#[test]
fn stereo_on_an_eight_channel_hdmi_output_is_padded_with_silence() {
    let directory = TempDir::new("hdmi");
    let path = wav_channels(&directory.0, "stereo.wav", 2, 20_000);
    let (opener, recorded) = channel_opener(&[8]);
    let mut options = options();
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);

    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.last().map(|format| format.channels), Some(8));
    let stereo = decoded(&path);
    assert_eq!(recorded.samples[..2], stereo[..], "gauche et droite intactes");
    assert!(recorded.samples[2..].iter().all(|plane| plane.len() == stereo[0].len() && plane.iter().all(|&sample| sample == 0.0)), "autres canaux muets");
}

#[test]
fn wider_layouts_are_only_tried_when_the_output_refuses_the_format() {
    let directory = TempDir::new("busy");
    let path = wav_channels(&directory.0, "mono.wav", 1, 4_000);
    let attempts = Arc::new(Mutex::new(0usize));
    let counted = Arc::clone(&attempts);
    let opener: OutputOpener = Arc::new(move |_: AudioSpec, _: &OutputOptions| {
        *counted.lock().unwrap() += 1;
        Err(io::Error::other("périphérique occupé"))
    });
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(events.next_timeout(Duration::from_millis(20)), Some(PlayerEvent::Error { .. })) {
        assert!(Instant::now() < deadline, "aucune erreur signalée");
    }
    assert_eq!(*attempts.lock().unwrap(), 1, "une erreur autre qu'un refus de format ne fait rien essayer d'autre");
}

/// Sortie partagée (mixeur du système) : flottants, toute fréquence acceptée.
fn shared_mock() -> (OutputOpener, Arc<Mutex<Recorded>>) {
    let recorded = Arc::new(Mutex::new(Recorded::default()));
    let shared = Arc::clone(&recorded);
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, _: &OutputOptions| -> io::Result<Box<dyn AudioOutput>> {
        let format = HardwareFormat {
            sample_rate: spec.sample_rate,
            channels: spec.channels,
            sample: HardwareSample::F32Le,
            valid_bits: 32,
            exclusive: false,
            bit_perfect: false,
            dop: false,
            period_frames: 1024,
            buffer_frames: 4096,
            note: None,
        };
        shared.lock().unwrap().opened.push(format.clone());
        Ok(Box::new(MockOutput { format, state: OutputState::Stopped, played: 0, recorded: Arc::clone(&shared), dop: None, lag: 0 }))
    });
    (opener, recorded)
}

/// 44,1 kHz 16 bits, 48 kHz 16 bits, puis 44,1 kHz 24 bits.
fn mixed_formats(directory: &Path) -> [PathBuf; 3] {
    [
        wav_pcm(directory, "a.wav", 2, 44_100, 16, 20_000),
        wav_pcm(directory, "b.wav", 2, 48_000, 16, 24_000),
        wav_pcm(directory, "c.wav", 2, 44_100, 24, 20_000),
    ]
}

#[test]
fn a_shared_output_stays_open_across_rates_and_depths() {
    let directory = TempDir::new("shared");
    let paths = mixed_formats(&directory.0);
    let (opener, recorded) = shared_mock();
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all(&paths, 0).unwrap();
    let seen = until_finished(&events);

    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1, "une seule ouverture : {:?}", recorded.opened);
    assert_eq!(started_paths(&seen), [(paths[0].clone(), false), (paths[1].clone(), true), (paths[2].clone(), true)]);
    let left = &recorded.samples[0];
    let expected = 20_000 + 22_050 + 20_000;
    assert!(left.len().abs_diff(expected) <= 2, "{} trames au lieu de {expected}", left.len());
    // Hors du passage rééchantillonné, les échantillons sont intacts.
    assert_eq!(left[..20_000], decoded(&paths[0])[0][..]);
    let tail: Vec<f64> = (0..20_000).map(|index| f64::from(ramp(index, 0, 24)) / 8_388_608.0).collect();
    assert_eq!(left[left.len() - 20_000..], tail[..]);
}

#[test]
fn an_exclusive_output_is_reopened_for_each_native_format() {
    let directory = TempDir::new("exclusive-formats");
    let paths = mixed_formats(&directory.0);
    let (opener, recorded) = mock(None, true);
    let mut options = options();
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    player.play_all(&paths, 0).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    let rates: Vec<u32> = recorded.opened.iter().map(|format| format.sample_rate).collect();
    assert_eq!(rates, [44_100, 48_000, 44_100], "bit-perfect : chaque format natif rouvre la sortie");
}

#[test]
fn replay_gain_falls_back_is_bounded_and_leaves_untagged_files_without_preamp() {
    use super::super::track_source::replay_gain_db;
    let settings = ReplayGainSettings { mode: super::super::ReplayGainMode::Track, preamp_db: 3.0, fallback_db: -2.0, prevent_clipping: true };
    let close = |value: Option<f32>, expected: f32| value.is_some_and(|value| (value - expected).abs() < 1e-3);
    let mut tags = crate::tags::Tags::default();
    assert!(close(replay_gain_db(&tags, false, &settings), -2.0), "sans tag : repli seul, sans préampli");
    tags.set(TagKey::ReplayGainAlbumGain, "-7,5 dB");
    assert!(close(replay_gain_db(&tags, false, &settings), -4.5), "gain de piste absent : celui de l'album");
    tags.set(TagKey::ReplayGainTrackGain, "+40 dB");
    assert!(close(replay_gain_db(&tags, false, &settings), 12.0), "tag aberrant borné");
    tags.set(TagKey::ReplayGainTrackPeak, "-0.5");
    assert_eq!(tags.replay_gain().track_peak, None, "crête écrite en dB ignorée");
    tags.set(TagKey::ReplayGainTrackPeak, "0,5");
    assert!(close(replay_gain_db(&tags, false, &settings), 6.0206), "crête respectée");
    tags.set(TagKey::ReplayGainTrackGain, "-1 dB");
    assert!(close(replay_gain_db(&tags, true, &settings), -4.5), "gain d'album demandé");
}

fn with_gains(path: &Path, album: &str, track_gain: &str, album_gain: &str) {
    let mut tags = read_tags(path).unwrap();
    tags.set(TagKey::Album, album);
    tags.set(TagKey::ReplayGainTrackGain, track_gain);
    tags.set(TagKey::ReplayGainAlbumGain, album_gain);
    write_tags(path, &tags, &WriteOptions::default()).unwrap();
}

#[test]
fn smart_replay_gain_keeps_the_album_level_after_a_seek() {
    let directory = TempDir::new("smart-seek");
    let first = wav(&directory.0, "a.wav", 20_000, 21);
    let second = wav(&directory.0, "b.wav", 44_100 * 4, 22);
    for path in [&first, &second] {
        // Piste : ×0,25 ; album : ×0,5.
        with_gains(path, "Album", "-12.0412 dB", "-6.0206 dB");
    }
    let (opener, recorded) = mock(None, true);
    let replay_gain = ReplayGainSettings { mode: super::super::ReplayGainMode::Smart, ..ReplayGainSettings::default() };
    let player = AudioPlayer::with_opener(PlayerOptions { replay_gain, ..options() }, opener).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "la seconde piste n'a pas commencé");
        if let Some(PlayerEvent::TrackStarted { path, .. }) = events.next_timeout(Duration::from_millis(20))
            && path == second
        {
            break;
        }
    }
    player.seek(1.0).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    let reference = decoded(&second);
    for index in [10_000, 60_000] {
        let (value, expected) = (recorded.samples[0][index], reference[0][44_100 + index] * 0.5);
        assert!((value - expected).abs() < 1e-4, "trame {index} : {value} au lieu de {expected} (gain d'album)");
    }
}

/// Lecture qui échoue une fois arrivée à `fail_at` octets (réseau coupé, NAS qui décroche).
struct BrokenReader {
    data: std::io::Cursor<Vec<u8>>,
    fail_at: u64,
}

impl std::io::Read for BrokenReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let position = self.data.position();
        if position >= self.fail_at {
            return Err(io::Error::new(io::ErrorKind::ConnectionReset, "connexion coupée"));
        }
        let allowed = buffer.len().min((self.fail_at - position) as usize);
        self.data.read(&mut buffer[..allowed])
    }
}

impl std::io::Seek for BrokenReader {
    fn seek(&mut self, to: std::io::SeekFrom) -> io::Result<u64> {
        self.data.seek(to)
    }
}

/// Flux progressifs qui cassent à `fail_at` octets lors des `broken` premières ouvertures.
fn breaking_sources(path: &Path, broken: usize, fail_at: u64) -> (SourceProvider, Arc<Mutex<usize>>) {
    use crate::decoder::{StreamInput, StreamKind};
    let (known, bytes) = (path.to_path_buf(), std::fs::read(path).unwrap());
    let opened = Arc::new(Mutex::new(0usize));
    let count = Arc::clone(&opened);
    let sources: SourceProvider = Arc::new(move |path: &Path| {
        if path != known {
            return None;
        }
        let mut opened = count.lock().unwrap();
        *opened += 1;
        let fail_at = if *opened <= broken { fail_at } else { u64::MAX };
        let len = Some(bytes.len() as u64);
        Some(Ok(StreamInput { reader: Box::new(BrokenReader { data: std::io::Cursor::new(bytes.clone()), fail_at }), kind: StreamKind::Progressive { len }, format: None }))
    });
    (sources, opened)
}

#[test]
fn a_read_error_reopens_the_track_where_it_stopped() {
    let directory = TempDir::new("read-retry");
    let path = wav(&directory.0, "a.wav", 44_100 * 3, 31);
    let (sources, opened) = breaking_sources(&path, 1, 300_000);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    let seen = until_finished(&events);
    assert!(!seen.iter().any(|event| matches!(event, PlayerEvent::Error { .. })), "{seen:?}");
    assert_eq!(*opened.lock().unwrap(), 2, "rouverte une fois");
    assert_eq!(recorded.lock().unwrap().samples, decoded(&path), "rien de perdu ni de répété");
}

#[test]
fn a_source_that_keeps_failing_gives_up_and_plays_the_next_track() {
    let directory = TempDir::new("read-give-up");
    let broken = wav(&directory.0, "a.wav", 44_100 * 3, 32);
    let next = wav(&directory.0, "b.wav", 20_000, 33);
    let (sources, opened) = breaking_sources(&broken, usize::MAX, 300_000);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play_all([&broken, &next], 0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(seen.iter().filter(|event| matches!(event, PlayerEvent::Error { .. })).count(), 1, "{seen:?}");
    assert_eq!(*opened.lock().unwrap(), 1 + RETRY_COUNT, "trois nouvelles tentatives");
    let samples = &recorded.lock().unwrap().samples;
    let tail = decoded(&next);
    assert_eq!(samples[0][samples[0].len() - tail[0].len()..], tail[0][..], "la suivante est jouée en entier");
}

const RETRY_COUNT: usize = 3;

#[test]
fn a_chained_ogg_radio_announces_each_song_when_it_is_heard() {
    use crate::decoder::{StreamInput, StreamKind};
    let directory = TempDir::new("chained-tags");
    let fixture = include_bytes!("../decoder/ogg/ogg_fixture_vorbis_stereo.ogg");
    let mut stream = Vec::new();
    for title in ["Un", "Deux"] {
        let path = directory.0.join(format!("{title}.ogg"));
        std::fs::write(&path, fixture).unwrap();
        let mut tags = Tags::default();
        tags.set(TagKey::Title, title);
        write_tags(&path, &tags, &WriteOptions::default()).unwrap();
        stream.extend(std::fs::read(&path).unwrap());
    }
    let first_song = open_audio_decoder(directory.0.join("Un.ogg"), DecoderOptions::default()).unwrap().total_frames().unwrap() as usize;
    let live_path = PathBuf::from("radio://chainee");
    let wanted = live_path.clone();
    let sources: SourceProvider = Arc::new(move |path: &Path| {
        (path == wanted).then(|| Ok(StreamInput { reader: Box::new(std::io::Cursor::new(stream.clone())), kind: StreamKind::Live, format: None }))
    });
    // Une demi-seconde écrite d'avance sur ce qu'on entend.
    let lag = 22_050;
    let (opener, recorded) = mock_with_lag(None, true, lag);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    player.play(&live_path).unwrap();
    // (titre annoncé, titre de l'état à ce moment, trames déjà écrites).
    let mut announced = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "la radio ne s'est pas terminée : {announced:?}");
        match events.next_timeout(Duration::from_millis(1)) {
            Some(PlayerEvent::TagsChanged { tags, path, .. }) => {
                assert_eq!(path, live_path);
                let written = recorded.lock().unwrap().samples.first().map_or(0, Vec::len);
                let status = player.status().stream_tags.and_then(|tags| tags.get(&TagKey::Title).map(str::to_string));
                announced.push((tags.get(&TagKey::Title).map(str::to_string), status, written));
            }
            Some(PlayerEvent::QueueFinished) => break,
            _ => {}
        }
    }
    let titles: Vec<_> = announced.iter().map(|(title, status, _)| (title.clone(), status.clone())).collect();
    let (un, deux) = (Some("Un".to_string()), Some("Deux".to_string()));
    assert_eq!(titles, [(un.clone(), un), (deux.clone(), deux)]);
    // Le second titre arrive quand le second morceau s'entend : ni à son décodage (2 s
    // d'avance), ni à son écriture (une demi-seconde avant d'être entendu) ; à un bloc de
    // 50 ms près, celui qui contient le début du morceau.
    let heard = first_song + lag as usize - 2_205;
    assert!(announced[1].2 >= heard, "{} trames écrites, entendu à {heard}", announced[1].2);
}

/// Sortie tenue par une autre application : le DSD est refusé, le PCM part en partagé.
fn busy_opener() -> (OutputOpener, Arc<Mutex<Recorded>>) {
    let (inner, recorded) = mock(None, true);
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| -> io::Result<Box<dyn AudioOutput>> {
        if spec.format == SampleFormat::Dsd {
            return Err(io::Error::new(io::ErrorKind::ResourceBusy, "occupé"));
        }
        let shared = OutputOptions { exclusive: false, ..options.clone() };
        Ok(FallbackOutput::wrap(inner(spec, &shared)?, Some(OutputFallback::DeviceBusy), Some("exclusif refusé : occupé".into())))
    });
    (opener, recorded)
}

#[test]
fn a_busy_device_is_reported_even_when_dsd_gets_converted() {
    let directory = TempDir::new("busy");
    let (opener, _) = busy_opener();
    let mut options = options();
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    // PCM : le repli de la sortie est rendu tel quel, avec sa note.
    player.play(wav(&directory.0, "a.wav", 44_100, 2)).unwrap();
    wait_started(&events);
    let status = player.status();
    assert_eq!(status.chain.and_then(|chain| chain.fallback), Some(OutputFallback::DeviceBusy));
    let hardware = status.hardware.expect("sortie ouverte");
    assert!(!hardware.exclusive);
    assert_eq!(hardware.note.as_deref(), Some("exclusif refusé : occupé"));
    until_finished(&events);
    // DSD : converti en PCM, mais la raison reste « occupé », pas « DoP refusé ».
    player.play(dsf(&directory.0, "b.dsf", 2, 0x69)).unwrap();
    wait_started(&events);
    let chain = player.status().chain.expect("chaîne publiée");
    assert!(chain.dsd_to_pcm.is_some());
    assert_eq!(chain.fallback, Some(OutputFallback::DeviceBusy));
    until_finished(&events);
}

#[test]
fn a_bit_perfect_track_has_no_fallback() {
    let directory = TempDir::new("no-fallback");
    let (opener, _) = mock(Some(vec![44_100]), true);
    let mut options = options();
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    player.play(wav(&directory.0, "a.wav", 44_100, 5)).unwrap();
    wait_started(&events);
    assert_eq!(player.status().chain.and_then(|chain| chain.fallback), None);
    until_finished(&events);
}

// ----- Tampon vide (disque lent, piste suivante lente) -----

/// Lecture qui s'arrête `pause` une seule fois en arrivant à `stall_at` octets (disque en
/// veille, iCloud qui télécharge).
struct StallingReader {
    data: std::io::Cursor<Vec<u8>>,
    stall_at: u64,
    pause: Duration,
    stalled: bool,
}

impl std::io::Read for StallingReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let position = self.data.position();
        if !self.stalled && position >= self.stall_at {
            std::thread::sleep(self.pause);
            self.stalled = true;
        }
        let allowed = if self.stalled { buffer.len() } else { buffer.len().min((self.stall_at - position) as usize) };
        self.data.read(&mut buffer[..allowed])
    }
}

impl std::io::Seek for StallingReader {
    fn seek(&mut self, to: std::io::SeekFrom) -> io::Result<u64> {
        self.data.seek(to)
    }
}

/// Flux des fichiers `paths` : `stall_at` octets puis une attente de `stall` ; `open_delay`
/// à l'ouverture des fichiers suivants (piste longue à ouvrir).
fn slow_sources(paths: &[&Path], stall_at: u64, stall: Duration, open_delay: Duration) -> SourceProvider {
    use crate::decoder::{StreamInput, StreamKind};
    let files: Vec<(PathBuf, Vec<u8>)> = paths.iter().map(|path| (path.to_path_buf(), std::fs::read(path).unwrap())).collect();
    let first = paths[0].to_path_buf();
    Arc::new(move |path: &Path| {
        let (_, bytes) = files.iter().find(|(known, _)| known == path)?;
        if path != first {
            std::thread::sleep(open_delay);
        }
        let reader = StallingReader { data: std::io::Cursor::new(bytes.clone()), stall_at, pause: stall, stalled: false };
        Some(Ok(StreamInput { reader: Box::new(reader), kind: StreamKind::Progressive { len: Some(bytes.len() as u64) }, format: None }))
    })
}

fn small_reserve() -> PlayerOptions {
    PlayerOptions { buffer_seconds: 0.2, dsd_buffer_seconds: 0.2, ..options() }
}

fn underruns(events: &[PlayerEvent]) -> Vec<(QueueItemId, f64)> {
    events
        .iter()
        .filter_map(|event| match event {
            PlayerEvent::BufferUnderrun { item, silence_seconds, .. } => Some((*item, *silence_seconds)),
            _ => None,
        })
        .collect()
}

/// Marqueurs DoP alternés d'un bout à l'autre ; renvoie les octets du canal gauche.
fn dop_left_channel(dop: &[u8]) -> Vec<u8> {
    let frames: Vec<&[u8]> = dop.chunks(8).collect();
    for (index, pair) in frames.windows(2).enumerate() {
        assert!(matches!((pair[0][3], pair[1][3]), (0x05, 0xFA) | (0xFA, 0x05)), "marqueurs rompus à la trame {index}");
    }
    frames.iter().flat_map(|frame| [frame[2], frame[1]]).collect()
}

fn dsd_left_channel(path: &Path) -> Vec<u8> {
    let mut decoder = open_audio_decoder(path, DecoderOptions::default()).unwrap();
    let mut bytes = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        bytes.extend_from_slice(block.dsd_plane(0).unwrap());
    }
    bytes
}

#[test]
fn dop_keeps_its_markers_while_the_disk_stalls() {
    let directory = TempDir::new("dop-stall");
    // Arrêt après la tête lue d'avance pour les tags (256 Ko) : en pleine lecture.
    let path = dsf_pattern(&directory.0, "a.dsf", 100);
    // 800 ms : marge sur le seuil de 300 ms quand la machine est chargée
    let sources = slow_sources(&[&path], 600_000, Duration::from_millis(800), Duration::ZERO);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(small_reserve(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    let seen = until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!((recorded.opened.len(), recorded.closes), (1, 1), "DAC ouvert une fois, fermé en fin de file");
    let left = dop_left_channel(&recorded.dop);
    let first = left.iter().position(|&byte| byte != 0x69).unwrap();
    let last = left.iter().rposition(|&byte| byte != 0x69).unwrap();
    let silence = left[first..=last].iter().filter(|&&byte| byte == 0x69).count();
    assert!(silence > 10_000, "silence DSD pendant l'attente du disque : {silence} octets");
    let music: Vec<u8> = left.into_iter().filter(|&byte| byte != 0x69).collect();
    assert_eq!(music, dsd_left_channel(&path), "musique intacte et dans l'ordre");
    let reported = underruns(&seen);
    assert_eq!(reported.len(), 1, "{seen:?}");
    assert_eq!(reported[0].0, item);
    assert!(reported[0].1 >= 0.3, "durée du silence : {}", reported[0].1);
}

#[test]
fn a_late_next_track_keeps_the_dop_stream_running() {
    let directory = TempDir::new("dop-late");
    let first = dsf_pattern(&directory.0, "a.dsf", 12);
    let second = dsf_pattern(&directory.0, "b.dsf", 12);
    let sources = slow_sources(&[&first, &second], u64::MAX, Duration::ZERO, Duration::from_millis(800));
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(small_reserve(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    let items = player.play_all([&first, &second], 0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen), [(first.clone(), false), (second.clone(), true)], "enchaînée sur le même flux");
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1);
    let music: Vec<u8> = dop_left_channel(&recorded.dop).into_iter().filter(|&byte| byte != 0x69).collect();
    assert_eq!(music, [dsd_left_channel(&first), dsd_left_channel(&second)].concat());
    assert_eq!(underruns(&seen).iter().map(|(item, _)| *item).collect::<Vec<_>>(), [items[1]], "attente de la suivante signalée");
}

#[test]
fn skipping_and_seeking_in_dop_keep_the_stream() {
    let directory = TempDir::new("dop-skip");
    let first = dsf_pattern(&directory.0, "a.dsf", 400);
    let second = dsf_pattern(&directory.0, "b.dsf", 400);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all([&first, &second], 0).unwrap();
    wait_started(&events);
    player.next().unwrap();
    wait_started(&events);
    player.seek(1.0).unwrap();
    let seen = until_finished(&events);
    assert!(!seen.iter().any(|event| matches!(event, PlayerEvent::Error { .. })), "{seen:?}");
    let recorded = recorded.lock().unwrap();
    assert_eq!((recorded.opened.len(), recorded.flushes), (1, 0), "jamais vidé ni rouvert : le DAC garde le DSD");
    let music: Vec<u8> = dop_left_channel(&recorded.dop).into_iter().filter(|&byte| byte != 0x69).collect();
    // Après le déplacement à 1 s : la fin de la seconde piste, intacte.
    let tail = dsd_left_channel(&second);
    let from = 2_822_400 / 8;
    assert!(music.ends_with(&tail[from..]), "fin de la piste jouée depuis 1 s");
    assert!(underruns(&seen).is_empty(), "un saut n'est pas un manque : {seen:?}");
}

#[test]
fn pcm_underrun_is_reported_without_added_silence() {
    let directory = TempDir::new("pcm-stall");
    let path = wav(&directory.0, "a.wav", 44_100 * 4, 41);
    let sources = slow_sources(&[&path], 500_000, Duration::from_millis(400), Duration::ZERO);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(small_reserve(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    let seen = until_finished(&events);
    assert_eq!(recorded.lock().unwrap().samples, decoded(&path), "PCM intact, rien d'ajouté");
    assert_eq!(underruns(&seen).iter().map(|(item, _)| *item).collect::<Vec<_>>(), [item]);
}

#[test]
fn pause_seek_and_start_are_not_underruns() {
    let directory = TempDir::new("no-underrun");
    let path = wav(&directory.0, "a.wav", 44_100 * 4, 42);
    let (opener, _) = mock(None, true);
    let player = AudioPlayer::with_opener(small_reserve(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    player.pause().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    player.resume().unwrap();
    player.seek(2.0).unwrap();
    let seen = until_finished(&events);
    assert!(underruns(&seen).is_empty(), "{seen:?}");
}

#[test]
fn dsd_reserve_follows_dsd_buffer_seconds() {
    let directory = TempDir::new("dsd-reserve");
    let path = dsf_pattern(&directory.0, "a.dsf", 1000);
    let options = PlayerOptions { buffer_seconds: 0.5, dsd_buffer_seconds: 3.0, ..PlayerOptions::default() };
    let (opener, _) = mock(None, true);
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    player.pause().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let buffered = player.status().buffered_seconds;
    assert!(buffered > 2.0, "réserve DSD de {buffered} s");
    player.stop().unwrap();
}

// ----- Sortie gardée après l'arrêt -----

fn keeping(exclusive: u64, shared: u64) -> PlayerOptions {
    PlayerOptions { keep_output_after_stop: KeepOutput { exclusive: Duration::from_millis(exclusive), shared: Duration::from_millis(shared) }, ..options() }
}

#[test]
fn the_output_is_kept_after_the_queue_ends_then_released() {
    let directory = TempDir::new("keep-end");
    let path = wav(&directory.0, "a.wav", 20_000, 51);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(keeping(5_000, 300), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    assert_eq!(recorded.lock().unwrap().closes, 0, "gardée après la fin de la file");
    assert_eq!(player.status().state, PlaybackState::Idle);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(recorded.lock().unwrap().closes, 1, "rendue à l'échéance (partagé : 300 ms)");
}

#[test]
fn playing_again_within_the_delay_reuses_the_output() {
    let directory = TempDir::new("keep-again");
    let first = wav(&directory.0, "a.wav", 20_000, 52);
    let second = wav(&directory.0, "b.wav", 20_000, 53);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(keeping(5_000, 5_000), opener).unwrap();
    let events = player.subscribe();
    player.play(&first).unwrap();
    wait_started(&events);
    player.stop().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    player.play(&second).unwrap();
    let seen = until_finished(&events);
    assert!(!seen.iter().any(|event| matches!(event, PlayerEvent::Error { .. })), "{seen:?}");
    let recorded = recorded.lock().unwrap();
    assert_eq!((recorded.opened.len(), recorded.closes), (1, 0), "une seule ouverture");
    let tail = decoded(&second);
    assert_eq!(recorded.samples[0][recorded.samples[0].len() - tail[0].len()..], tail[0][..], "la seconde jouée en entier");
}

#[test]
fn dop_kept_after_stop_keeps_its_markers_and_restarts_without_preroll() {
    let directory = TempDir::new("keep-dop");
    let first = dsf_pattern(&directory.0, "a.dsf", 400);
    let second = dsf_pattern(&directory.0, "b.dsf", 12);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(keeping(5_000, 0), opener).unwrap();
    let events = player.subscribe();
    player.play(&first).unwrap();
    wait_started(&events);
    player.stop().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    player.play(&second).unwrap();
    let seen = until_finished(&events);
    assert!(seen.iter().any(|event| matches!(event, PlayerEvent::TrackEnded { path, .. } if *path == second)), "fin entendue : {seen:?}");
    std::thread::sleep(Duration::from_millis(50));
    let recorded = recorded.lock().unwrap();
    assert_eq!((recorded.opened.len(), recorded.flushes, recorded.closes), (1, 0, 0), "ni vidée, ni rouverte, ni fermée");
    let music: Vec<u8> = dop_left_channel(&recorded.dop).into_iter().filter(|&byte| byte != 0x69).collect();
    assert!(music.ends_with(&dsd_left_channel(&second)), "seconde piste intacte après le silence");
}

#[test]
fn releasing_the_kept_output_closes_it_at_once() {
    let directory = TempDir::new("keep-release");
    let path = dsf_pattern(&directory.0, "a.dsf", 12);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(keeping(5_000, 5_000), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    assert_eq!(recorded.lock().unwrap().closes, 0);
    player.release_output().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(recorded.lock().unwrap().closes, 1, "rendue sur demande");
}

#[test]
fn a_new_format_reopens_the_kept_output() {
    let directory = TempDir::new("keep-format");
    let pcm = wav(&directory.0, "a.wav", 20_000, 54);
    let dsd = dsf_pattern(&directory.0, "b.dsf", 12);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(keeping(5_000, 5_000), opener).unwrap();
    let events = player.subscribe();
    player.play(&pcm).unwrap();
    until_finished(&events);
    player.play(&dsd).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!((recorded.opened.len(), recorded.closes), (2, 1), "PCM fermée, DoP ouvert");
    assert!(recorded.opened[1].dop);
}

/// DSF 5.1 en DSD64, chaque canal à un niveau constant (`levels_51`).
fn dsf_51(directory: &Path, name: &str, seconds: f64) -> PathBuf {
    use crate::transcoder::remodulator_tests::{constant, levels_51, write_dsf};
    let bytes = (2_822_400.0 * seconds / 8.0) as usize;
    let planes: Vec<Vec<u8>> = levels_51().iter().enumerate().map(|(channel, &level)| constant(level, bytes, channel as u32 + 5)).collect();
    let path = directory.join(name);
    write_dsf(&path, 2_822_400, &planes);
    path
}

/// Canal `channel` d'un flux DoP stéréo, sans les silences DSD (amorce, attente du décodage).
fn dop_channel_without_silence(dop: &[u8], channel: usize) -> Vec<u8> {
    let frames: Vec<&[u8]> = dop.chunks(8).collect();
    for (index, pair) in frames.windows(2).enumerate() {
        assert!(matches!((pair[0][3], pair[1][3]), (0x05, 0xFA) | (0xFA, 0x05)), "marqueurs rompus à la trame {index}");
    }
    let bytes: Vec<u8> = frames.iter().flat_map(|frame| [frame[channel * 4 + 2], frame[channel * 4 + 1]]).collect();
    let mut kept = Vec::with_capacity(bytes.len());
    for run in bytes.chunk_by(|a, b| (*a == 0x69) == (*b == 0x69)) {
        if run[0] != 0x69 || run.len() < 32 {
            kept.extend_from_slice(run);
        }
    }
    kept
}

/// Niveau moyen d'un canal DSD64 (moitié centrale).
fn dsd_level(bytes: &[u8]) -> f64 {
    let mut converter = crate::transcoder::DsdToPcm::new(2_822_400, 1).unwrap();
    let mut pcm = vec![Vec::new()];
    converter.process(&[bytes], &mut pcm);
    let middle = &pcm[0][pcm[0].len() / 4..pcm[0].len() * 3 / 4];
    middle.iter().map(|&sample| f64::from(sample)).sum::<f64>() / middle.len() as f64
}

fn stereo_dsd_options() -> PlayerOptions {
    PlayerOptions { multichannel_dsd: MultichannelDsd::StereoDsd, ..options() }
}

#[test]
fn surround_dsd_on_a_stereo_dop_dac_is_remodulated_in_dsd() {
    use crate::transcoder::remodulator_tests::{expected_mix, levels_51};
    let directory = TempDir::new("remodulated");
    let path = dsf_51(&directory.0, "surround.dsf", 0.4);
    let (opener, recorded) = channel_opener(&[2]);
    let player = AudioPlayer::with_opener(stereo_dsd_options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    let chain = player.status().chain.expect("chaîne publiée");
    assert!(chain.dsd_remodulated && chain.downmixed, "{chain:?}");
    assert_eq!((chain.dsd_to_pcm, chain.fallback), (None, Some(OutputFallback::FormatRefused)));
    until_finished(&events);

    let recorded = recorded.lock().unwrap();
    assert!(recorded.opened.iter().all(|format| format.dop && format.channels == 2), "{:?}", recorded.opened);
    let (left, right) = expected_mix(levels_51());
    for (channel, expected) in [left, right].into_iter().enumerate() {
        let bytes = dop_channel_without_silence(&recorded.dop, channel);
        assert!(bytes.len() * 8 > 2_822_400 * 3 / 10, "{} octets recodés", bytes.len());
        let level = dsd_level(&bytes);
        assert!((level - expected).abs() < 5e-3, "canal {channel} : {level} au lieu de {expected}");
    }
}

#[test]
fn surround_dsd_goes_to_pcm_by_default() {
    let directory = TempDir::new("surround-pcm");
    let path = dsf_51(&directory.0, "surround.dsf", 0.2);
    let (opener, recorded) = channel_opener(&[2]);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    let chain = player.status().chain.expect("chaîne publiée");
    assert!(!chain.dsd_remodulated && chain.downmixed, "{chain:?}");
    assert_eq!(chain.dsd_to_pcm, Some(176_400));
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert!(recorded.opened.last().is_some_and(|format| !format.dop && format.channels == 2), "{:?}", recorded.opened);
}

#[test]
fn surround_dsd_falls_back_to_pcm_when_the_dac_refuses_dsd() {
    let directory = TempDir::new("remodulated-refused");
    let path = dsf_51(&directory.0, "surround.dsf", 0.2);
    let (inner, recorded) = mock(None, false);
    let opener: OutputOpener = Arc::new(move |spec: AudioSpec, options: &OutputOptions| {
        if spec.channels > 2 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "deux canaux au plus"));
        }
        inner(spec, options)
    });
    let player = AudioPlayer::with_opener(stereo_dsd_options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    wait_started(&events);
    let chain = player.status().chain.expect("chaîne publiée");
    // PCM réduit depuis la source, pas depuis le DSD recodé
    assert!(!chain.dsd_remodulated && chain.downmixed, "{chain:?}");
    assert_eq!(chain.dsd_to_pcm, Some(176_400));
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1, "{:?}", recorded.opened);
    assert_eq!((recorded.opened[0].channels, recorded.opened[0].sample_rate), (2, 176_400));
}

#[test]
fn cue_ranges_of_a_surround_dsd_are_remodulated_gapless() {
    let directory = TempDir::new("remodulated-cue");
    let album = dsf_51(&directory.0, "album.dsf", 0.4);
    let tracks = [(0, Some(15)), (15, None)].map(|(start, end)| TrackRef::with_range(&album, TrackRange::new(start, end)));
    let (opener, recorded) = channel_opener(&[2]);
    let player = AudioPlayer::with_opener(stereo_dsd_options(), opener).unwrap();
    let events = player.subscribe();
    player.play_all(tracks, 0).unwrap();
    let seen = until_finished(&events);
    assert_eq!(started_paths(&seen), [(album.clone(), false), (album.clone(), true)], "seconde plage enchaînée sans réouverture");
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 1);
    let bytes = dop_channel_without_silence(&recorded.dop, 0);
    let expected = 2_822_400 * 4 / 10 / 8;
    assert!(bytes.len().abs_diff(expected) < 2 * 4096, "{} octets pour {expected}", bytes.len());
}

#[path = "audio_player_loop_tests.rs"]
mod loops;
