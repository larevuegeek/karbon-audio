//! Sortie AirPlay du lecteur : `AirplayTarget` ouvre (ou reprend) la session avec
//! l'appareil choisi et rend une `AudioOutput` qui y dépose le son, converti en 16 bits.

use super::airplay_device::AirplayDevice;
use super::airplay_failure::AirplayFailure;
use super::airplay_session::{DisplayRequest, FEED_FRAMES, NowPlaying, SAMPLE_RATE, Session};
use super::airplay_volume::DeviceVolume;
use super::airplay2::airplay2_route::Airplay2Route;
use super::airplay2::{Airplay2Device, Airplay2Report, AirplayEndpoint, AirplayOptions};
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::output::{AudioOutput, HardwareFormat, HardwareSample, OutputOptions, OutputState};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Trames converties au plus par écriture.
const WRITE_FRAMES: usize = 4096;

/// Appareil AirPlay choisi comme sortie. Les clones partagent la même session, qui reste
/// ouverte d'une piste à l'autre et se ferme d'elle-même après 30 s sans lecture.
#[derive(Clone)]
pub struct AirplayTarget {
    device: AirplayDevice,
    /// AirPlay 2 essayé d'abord.
    airplay2: Option<Arc<Airplay2Route>>,
    session: Arc<Mutex<Option<Arc<Session>>>>,
    /// Dernière ouverture ratée.
    failure: Arc<Mutex<Option<AirplayFailure>>>,
    volume: DeviceVolume,
    outputs: Arc<AtomicU64>,
}

impl AirplayTarget {
    pub fn new(device: AirplayDevice) -> Self {
        Self { device, airplay2: None, session: Arc::new(Mutex::new(None)), failure: Arc::new(Mutex::new(None)), volume: DeviceVolume::default(), outputs: Arc::new(AtomicU64::new(1)) }
    }

    /// Comme `new`, en AirPlay 2 si `options` le permet et que l'appareil l'annonce. S'il refuse
    /// alors la session ou notre horloge, AirPlay 1 prend le relais quand il l'annonce aussi.
    pub fn with_options(endpoint: &AirplayEndpoint, options: &AirplayOptions) -> Self {
        let second = endpoint.airplay2.as_ref().filter(|_| options.airplay2 || endpoint.airplay1.is_none());
        let shown = second.map(|device| AirplayDevice { id: endpoint.id.clone(), ..device.as_device() }).or_else(|| endpoint.airplay1.clone());
        let mut target = Self::new(shown.unwrap_or_else(|| Airplay2Device::at(&endpoint.name, endpoint.ip, 0).as_device()));
        target.airplay2 = second.map(|device| Arc::new(Airplay2Route { device: device.clone(), options: options.clone(), fallback: endpoint.airplay1.clone(), journal: Default::default() }));
        target
    }

    pub fn device(&self) -> &AirplayDevice {
        &self.device
    }

    /// Déroulé de la dernière connexion AirPlay 2 ; `None` pour un appareil ouvert en AirPlay 1.
    pub fn airplay2_report(&self) -> Option<Airplay2Report> {
        self.airplay2.as_ref().map(|route| route.journal.report())
    }

    /// Vrai si la session ouverte est en AirPlay 2 (faux après un repli).
    pub fn is_airplay2(&self) -> bool {
        self.session.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|session| session.airplay2)
    }

    /// Sortie pour le format `spec` : 44,1 kHz, mono ou stéréo, PCM. Le reste est refusé
    /// (`Unsupported`) : le lecteur convertit alors (rééchantillonnage, réduction stéréo,
    /// DSD → PCM).
    pub fn open(&self, spec: AudioSpec, _options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
        if spec.format == SampleFormat::Dsd || spec.sample_rate != SAMPLE_RATE || !(1..=2).contains(&spec.channels) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "AirPlay : 44,1 kHz stéréo seulement"));
        }
        let session = self.session()?;
        let id = self.outputs.fetch_add(1, Ordering::Relaxed);
        {
            let mut feed = session.feed();
            feed.attached = Some(id);
            feed.paused = false;
            feed.reset();
        }
        session.changed.notify_all();
        let bits = match spec.format {
            SampleFormat::Int { bits } => bits,
            _ => 32,
        };
        let format = HardwareFormat {
            sample_rate: SAMPLE_RATE,
            channels: 2,
            sample: HardwareSample::S16Le,
            valid_bits: 16,
            exclusive: false,
            bit_perfect: spec.channels == 2 && matches!(spec.format, SampleFormat::Int { bits } if bits <= 16),
            dop: false,
            period_frames: super::airplay_alac::FRAMES_PER_PACKET as u32,
            buffer_frames: session.latency_frames as u32,
            note: Some(format!("AirPlay{} — {}", if session.airplay2 { " 2" } else { "" }, self.device.name)),
        };
        Ok(Box::new(AirplayOutput { session, id, format, channels: usize::from(spec.channels), bits, state: OutputState::Stopped, written: 0, dither: false, noise: 0x2545_F491 }))
    }

    /// Ouverture prête à passer au lecteur (`AudioPlayer::with_output`).
    #[cfg(feature = "player")]
    pub fn opener(&self) -> crate::player::OutputOpener {
        let target = self.clone();
        Arc::new(move |spec, options| target.open(spec, options))
    }

    /// Titre, pochette et durée du morceau qu'on entend, et sa position (au départ d'une
    /// piste, ou quand la position saute : déplacement, reprise).
    pub fn set_now_playing(&self, info: NowPlaying, position_seconds: f64) {
        self.request_display(DisplayRequest { info: Some(info), position_seconds });
    }

    /// Position entendue seulement (progression sur l'appareil).
    pub fn set_position(&self, position_seconds: f64) {
        self.request_display(DisplayRequest { info: None, position_seconds });
    }

    /// Volume de l'appareil lui-même (0 à 1), lu à l'ouverture de la session ; `None` avant, ou
    /// si l'appareil ne le donne pas (reste alors le volume logiciel du lecteur).
    pub fn volume(&self) -> Option<f32> {
        self.volume.level()
    }

    /// Règle le volume de l'appareil ; le son transmis reste intact. Session fermée, le réglage
    /// part à la prochaine ouverture. Faux si `volume` vaut `None` : rien n'est réglé.
    pub fn set_volume(&self, volume: f32) -> bool {
        self.volume.set(volume)
    }

    /// Pourquoi l'appareil ne joue pas ; `None` tant que la session va bien. À lire quand le
    /// lecteur émet `PlayerEvent::Error`, pour un message dans la langue de l'application.
    pub fn failure(&self) -> Option<AirplayFailure> {
        let failure = *self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        failure.or_else(|| {
            let slot = self.session.lock().unwrap_or_else(PoisonError::into_inner);
            slot.as_ref().filter(|session| session.feed().error.is_some()).map(|_| AirplayFailure::Lost)
        })
    }

    /// Ferme la session tout de suite (changement de sortie).
    pub fn close(&self) {
        if let Some(session) = self.session.lock().unwrap_or_else(PoisonError::into_inner).take() {
            session.shutdown();
        }
    }

    fn request_display(&self, request: DisplayRequest) {
        if let Some(session) = self.session.lock().unwrap_or_else(PoisonError::into_inner).as_ref().filter(|session| !session.is_dead()) {
            session.feed().display = Some(request);
            session.changed.notify_all();
        }
    }

    /// Session ouverte, ou ouverte maintenant (la précédente est perdue ou fermée).
    fn session(&self) -> io::Result<Arc<Session>> {
        let mut slot = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = slot.as_ref().filter(|session| !session.is_dead()) {
            return Ok(Arc::clone(session));
        }
        if let Some(old) = slot.take() {
            old.shutdown();
        }
        let opened = match &self.airplay2 {
            Some(route) => route.open(&self.volume),
            None => Session::open(&self.device, &self.volume),
        };
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = opened.as_ref().err().map(AirplayFailure::of_opening);
        let session = opened?;
        *slot = Some(Arc::clone(&session));
        Ok(session)
    }
}

struct AirplayOutput {
    session: Arc<Session>,
    id: u64,
    format: HardwareFormat,
    channels: usize,
    bits: u8,
    state: OutputState,
    /// Trames déposées depuis le dernier vidage.
    written: u64,
    dither: bool,
    /// Générateur du bruit de dither (xorshift).
    noise: u32,
}

impl AirplayOutput {
    fn lost(&self) -> io::Error {
        let feed = self.session.feed();
        match &feed.error {
            Some(error) => io::Error::new(io::ErrorKind::ConnectionAborted, error.clone()),
            None if feed.attached != Some(self.id) => io::Error::new(io::ErrorKind::NotConnected, "AirPlay : sortie remplacée"),
            None => io::Error::new(io::ErrorKind::ConnectionAborted, "AirPlay : session fermée"),
        }
    }

    fn usable(&self) -> bool {
        !self.session.is_dead() && self.session.feed().attached == Some(self.id)
    }

    /// Bruit triangulaire de ±1 LSB 16 bits.
    fn tpdf(&mut self) -> f32 {
        let mut next = || {
            self.noise ^= self.noise << 13;
            self.noise ^= self.noise >> 17;
            self.noise ^= self.noise << 5;
            self.noise as f32 / u32::MAX as f32
        };
        next() - next()
    }

    fn quantize(&mut self, value: f32) -> i16 {
        let noise = if self.dither { self.tpdf() } else { 0.0 };
        (value * 32_768.0 + noise).round().clamp(-32_768.0, 32_767.0) as i16
    }
}

impl AudioOutput for AirplayOutput {
    fn format(&self) -> &HardwareFormat {
        &self.format
    }

    fn state(&self) -> OutputState {
        self.state
    }

    fn set_dither(&mut self, enabled: bool) {
        self.dither = enabled;
    }

    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        let count = block.frames.saturating_sub(offset).min(WRITE_FRAMES);
        if count == 0 {
            return Ok(0);
        }
        // Place pour le morceau : la sortie avance au rythme de l'envoi.
        let mut feed = self.session.feed();
        while feed.samples.len() / 2 + count > FEED_FRAMES && !self.session.is_dead() && feed.attached == Some(self.id) {
            feed = self.session.changed.wait_timeout(feed, Duration::from_millis(50)).map_or_else(|poisoned| poisoned.into_inner().0, |(feed, _)| feed);
        }
        drop(feed);
        if !self.usable() {
            return Err(self.lost());
        }
        let mut samples = Vec::with_capacity(count * 2);
        let right = if self.channels == 2 { 1 } else { 0 };
        for frame in offset..offset + count {
            for channel in [0, right] {
                let sample = match block.planes {
                    AudioPlanes::Int(planes) if self.bits <= 16 => (planes[channel][frame] << (16 - u32::from(self.bits))) as i16,
                    AudioPlanes::Int(planes) => self.quantize(planes[channel][frame] as f32 / (1u64 << (self.bits - 1)) as f32),
                    AudioPlanes::Float(planes) => self.quantize(planes[channel][frame]),
                    AudioPlanes::Dsd(_) => 0,
                };
                samples.push(sample);
            }
        }
        self.session.feed().samples.extend(samples);
        self.session.changed.notify_all();
        self.written += count as u64;
        self.state = OutputState::Playing;
        Ok(count)
    }

    fn drain(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2) + Duration::from_secs_f64(self.session.latency_frames as f64 / f64::from(SAMPLE_RATE));
        let mut feed = self.session.feed();
        while (!feed.samples.is_empty() || feed.heard < feed.taken) && feed.attached == Some(self.id) && !self.session.is_dead() && Instant::now() < deadline {
            feed = self.session.changed.wait_timeout(feed, Duration::from_millis(20)).map_or_else(|poisoned| poisoned.into_inner().0, |(feed, _)| feed);
        }
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        let mut feed = self.session.feed();
        feed.paused = true;
        feed.flush = true;
        feed.reset();
        drop(feed);
        self.session.changed.notify_all();
        self.written = 0;
        self.state = OutputState::Paused;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.session.feed().paused = false;
        self.session.changed.notify_all();
        self.state = OutputState::Playing;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut feed = self.session.feed();
        if feed.attached == Some(self.id) {
            feed.flush = true;
            feed.reset();
        }
        drop(feed);
        self.session.changed.notify_all();
        self.written = 0;
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn played_frames(&self) -> io::Result<u64> {
        let feed = self.session.feed();
        Ok(if feed.attached == Some(self.id) { feed.heard } else { self.written })
    }

    fn latency_frames(&self) -> io::Result<u64> {
        Ok(self.written.saturating_sub(self.played_frames()?))
    }

    fn close(&mut self) -> io::Result<()> {
        let mut feed = self.session.feed();
        if feed.attached == Some(self.id) {
            feed.attached = None;
            feed.detached_at = Instant::now();
        }
        drop(feed);
        self.session.changed.notify_all();
        self.state = OutputState::Closed;
        Ok(())
    }

    fn deep_buffer(&self) -> bool {
        true
    }
}

impl Drop for AirplayOutput {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
