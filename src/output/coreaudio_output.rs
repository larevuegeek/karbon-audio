//! Sortie macOS CoreAudio.
//!
//! - Exclusif (`OutputOptions::exclusive`) : hog mode sur le périphérique, fréquence nominale
//!   réglée puis revérifiée, format physique entier d'au moins 24 bits, et un IOProc branché
//!   directement sur le périphérique (ni AudioQueue ni AUHAL). Le HAL reçoit du Float32 et le
//!   convertit vers l'entier du DAC : c'est exact jusqu'à 24 bits (mantisse d'un f32, conversion
//!   par une puissance de deux), donc bit-perfect. Le DSD part en DoP par ce chemin, avec le
//!   porteur à la fréquence DSD / 16.
//! - Partagé : AudioQueue alimentée en flottant 32 bits, à travers le mixeur de CoreAudio
//!   (jamais bit-perfect, pas de DoP).

use super::audio_output::{
    AudioOutput, FallbackOutput, HardwareFormat, HardwareSample, OutputDevice, OutputFallback, OutputOptions, OutputState,
    output_unsupported,
};
use super::coreaudio_ffi::{
    AudioQueue, DeviceInfo, IoProc, QueueFormat, available_nominal_rates, available_physical_formats,
    buffer_frame_range, buffer_frame_size, default_output_device, device_is_alive, hog_owner, manufacturer, nominal_rate, output_devices,
    output_stream_channels, output_streams, physical_format, set_nominal_rate, set_physical_format,
    toggle_hog_mode, transport_type, virtual_format,
};
use super::output_details::{OutputDeviceDetails, coreaudio_bus};
use super::coreaudio_plan::{
    ExclusiveCheck, StreamDescription, bit_perfect_verdict, choose_physical_format, describe_rates, physical_accepts,
    rate_declared, same_layout, same_rate, source_bits,
};
use super::coreaudio_render::{RenderShared, Renderer};
use super::device_capabilities::DeviceCapabilities;
use super::format_candidates::hardware_rate;
use super::period_buffer::PeriodBuffer;
use crate::decoder::{AudioBlock, AudioSpec, SampleFormat};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_BUFFER_MS: u32 = 150;
const BUFFER_COUNT: usize = 3;
/// Délai laissé au matériel pour appliquer une fréquence ou un format (changements asynchrones).
const SETTLE: Duration = Duration::from_millis(1000);
/// Sans appel de l'IOProc pendant ce temps, on vérifie que le périphérique existe encore.
const STALL: Duration = Duration::from_millis(200);
const POLL: Duration = Duration::from_millis(2);

pub fn list_devices() -> io::Result<Vec<OutputDevice>> {
    let default = default_output_device().ok();
    Ok(output_devices()?
        .into_iter()
        .map(|device| OutputDevice { is_default: Some(device.id) == default, id: device.uid, name: device.name })
        .collect())
}

pub fn list_details() -> io::Result<Vec<OutputDeviceDetails>> {
    let default = default_output_device().ok();
    Ok(output_devices()?
        .into_iter()
        .map(|device| {
            let mut details = OutputDeviceDetails::new(device.uid.clone(), device.name, Some(device.id) == default);
            details.manufacturer = manufacturer(device.id);
            details.bus = transport_type(device.id).and_then(coreaudio_bus);
            let channels: u32 = output_stream_channels(device.id).unwrap_or_default().iter().sum();
            details.max_channels = u16::try_from(channels).ok().filter(|&channels| channels > 0);
            details.direct_id = Some(device.uid);
            details
        })
        .collect())
}

pub fn open(spec: AudioSpec, device_id: Option<&str>, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    let dsd = spec.format == SampleFormat::Dsd;
    let devices = output_devices()?;
    let default = default_output_device().ok();
    let device = match device_id {
        Some(uid) => devices.iter().find(|device| device.uid == uid),
        None => devices.iter().find(|device| Some(device.id) == default),
    };
    if !options.exclusive {
        if dsd {
            return Err(output_unsupported(
                "DSD en DoP impossible via CoreAudio (mixeur flottant) : convertir le DSD en PCM",
            ));
        }
        return open_shared(spec, device, options, false, None);
    }
    let attempt = match device {
        Some(device) => open_exclusive(device, spec, options),
        None => Err(io::Error::new(io::ErrorKind::NotFound, "périphérique introuvable")),
    };
    match attempt {
        Ok(output) => Ok(Box::new(output)),
        // DoP n'a pas de repli : le mixeur détruirait les marqueurs.
        Err(error) if dsd => Err(output_unsupported(format!(
            "DSD en DoP impossible sur ce périphérique ({error}) : convertir le DSD en PCM"
        ))),
        Err(error) if options.strict_exclusive && error.kind() == io::ErrorKind::Unsupported => Err(error),
        // Périphérique occupé (hog mode d'une autre application) ou autre échec : partagé.
        Err(error) => {
            let fallback = OutputFallback::from_error(&error);
            let output = open_shared(spec, device, options, true, Some(format!("exclusif refusé : {error}")))?;
            Ok(FallbackOutput::wrap(output, Some(fallback), None))
        }
    }
}

/// Formats physiques que le premier flux de sortie déclare (le HAL convertit le Float32
/// reçu vers eux sans perte jusqu'à 24 bits) et format virtuel du mixeur.
pub fn capabilities(device_id: Option<&str>) -> io::Result<DeviceCapabilities> {
    let devices = output_devices()?;
    let default = default_output_device().ok();
    let device = match device_id {
        Some(uid) => devices.iter().find(|device| device.uid == uid),
        None => devices.iter().find(|device| Some(device.id) == default),
    }
    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "périphérique introuvable"))?;
    let ranges = available_nominal_rates(device.id)?;
    let stream = output_streams(device.id)?.first().copied();
    let available = stream.map(|stream| available_physical_formats(stream).unwrap_or_default()).unwrap_or_default();
    let mut capabilities = DeviceCapabilities::probe(false, |rate, candidate| {
        let float = candidate.sample == HardwareSample::F32Le;
        rate_declared(&ranges, rate) && physical_accepts(&available, rate, candidate.sample.bytes() as u32, u32::from(candidate.valid_bits), float)
    });
    if let Some(format) = stream.and_then(|stream| virtual_format(stream).ok()) {
        capabilities.mix_rate = Some(format.sample_rate.round() as u32);
        capabilities.mix_bits = u8::try_from(format.bits_per_channel).ok();
        capabilities.mix_channels = u16::try_from(format.channels_per_frame).ok();
    }
    capabilities.buffer_frames = buffer_frame_range(device.id).ok().filter(|&(low, high)| 0 < low && low <= high);
    Ok(capabilities)
}

// --- Exclusif ------------------------------------------------------------------------------

/// Attend `done` au plus `limit` (interrogation toutes les 5 ms).
fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Hog mode détenu par notre processus, rendu à la destruction.
struct HogMode {
    device: u32,
    /// Pris par ce guard (et donc à rendre).
    owned: bool,
}

impl HogMode {
    fn acquire(device: u32) -> io::Result<Self> {
        let me = std::process::id() as i32;
        match hog_owner(device)? {
            -1 => {}
            // Déjà à nous (sortie précédente pas encore fermée) : ne pas basculer, ce serait le rendre.
            owner if owner == me => return Ok(Self { device, owned: false }),
            owner => {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    format!("hog mode détenu par le processus {owner}"),
                ));
            }
        }
        let owner = toggle_hog_mode(device)?;
        if owner != me {
            // Bascule ratée : si on l'a quand même pris par erreur, le rendre.
            if hog_owner(device).is_ok_and(|owner| owner == me) {
                let _ = toggle_hog_mode(device);
            }
            return Err(io::Error::new(io::ErrorKind::ResourceBusy, format!("hog mode refusé (détenteur {owner})")));
        }
        Ok(Self { device, owned: true })
    }
}

impl Drop for HogMode {
    fn drop(&mut self) {
        // La propriété bascule : ne l'écrire que si on la détient encore.
        if self.owned && hog_owner(self.device).is_ok_and(|owner| owner == std::process::id() as i32) {
            let _ = toggle_hog_mode(self.device);
        }
    }
}

/// Fréquence et format physique d'origine, remis à la destruction.
struct DeviceSettings {
    device: u32,
    rate: Option<f64>,
    stream: Option<(u32, StreamDescription)>,
}

impl Drop for DeviceSettings {
    fn drop(&mut self) {
        if !device_is_alive(self.device) {
            return;
        }
        if let Some((stream, original)) = self.stream
            && physical_format(stream).is_ok_and(|current| current != original)
        {
            let _ = set_physical_format(stream, &original);
        }
        if let Some(rate) = self.rate
            && nominal_rate(self.device).is_ok_and(|current| current != rate)
            && set_nominal_rate(self.device, rate).is_ok()
        {
            // Attendre que la fréquence soit remise : une réouverture juste après ne la croise pas.
            wait_for(SETTLE, || nominal_rate(self.device).is_ok_and(|current| current == rate));
        }
    }
}

fn open_exclusive(device: &DeviceInfo, spec: AudioSpec, options: &OutputOptions) -> io::Result<CoreAudioExclusiveOutput> {
    let dop = spec.format == SampleFormat::Dsd;
    let rate = hardware_rate(&spec);
    // 1. Fréquence (ou porteur DoP) déclarée par le périphérique.
    let ranges = available_nominal_rates(device.id)?;
    if !rate_declared(&ranges, rate) {
        return Err(output_unsupported(format!(
            "{rate} Hz absent des fréquences de « {} » ({} Hz)",
            device.name,
            describe_rates(&ranges)
        )));
    }
    let outputs: u32 = output_stream_channels(device.id)?.iter().sum();
    if outputs < u32::from(spec.channels) {
        return Err(output_unsupported(format!("« {} » n'a que {outputs} canaux de sortie", device.name)));
    }
    // 2. Accès exclusif. Les guards se libèrent dans l'ordre inverse en cas d'échec.
    let hog = HogMode::acquire(device.id)?;
    let mut settings = DeviceSettings { device: device.id, rate: nominal_rate(device.id).ok(), stream: None };
    // 3. Fréquence nominale, appliquée de façon asynchrone.
    let rate_applied = || nominal_rate(device.id).is_ok_and(|current| same_rate(current, rate));
    if !rate_applied() {
        set_nominal_rate(device.id, f64::from(rate))
            .map_err(|error| output_unsupported(format!("fréquence {rate} Hz refusée : {error}")))?;
    }
    if !wait_for(SETTLE, rate_applied) {
        return Err(output_unsupported(format!("fréquence {rate} Hz non appliquée par le périphérique")));
    }
    // 4. Format physique entier sur le premier flux qui en propose un.
    let bits = source_bits(spec.format);
    let streams = output_streams(device.id)?;
    let choice = streams.iter().enumerate().find_map(|(index, &stream)| {
        let current = physical_format(stream).ok();
        let available = available_physical_formats(stream).unwrap_or_default();
        choose_physical_format(&available, current.as_ref(), rate, spec.channels, bits, dop)
            .map(|wanted| (index, stream, current, wanted))
    });
    let Some((stream_index, stream, current, wanted)) = choice else {
        return Err(output_unsupported(format!(
            "aucun format physique entier{} à {rate} Hz en {} canaux",
            if dop { " d'au moins 24 bits" } else { "" },
            spec.channels
        )));
    };
    settings.stream = current.map(|current| (stream, current));
    let applied = |format: &StreamDescription| same_layout(format, &wanted) && format.has_rate(rate);
    if !current.as_ref().is_some_and(applied) {
        set_physical_format(stream, &wanted)
            .map_err(|error| output_unsupported(format!("format physique {} refusé : {error}", wanted.describe())))?;
        if !wait_for(SETTLE, || physical_format(stream).is_ok_and(|format| applied(&format))) {
            return Err(output_unsupported(format!("format physique {} non appliqué", wanted.describe())));
        }
    }
    let virtual_format = virtual_format(stream)?;
    if !virtual_format.is_float32() {
        return Err(io::Error::other(format!("l'IOProc ne recevrait pas du Float32 ({})", virtual_format.describe())));
    }
    // 5. File et IOProc.
    let buffer_ms = if options.buffer_ms > 0 { options.buffer_ms } else { DEFAULT_BUFFER_MS };
    let io_frames = buffer_frame_size(device.id).unwrap_or(512).max(1) as usize;
    let wanted_frames = (u64::from(rate) * u64::from(buffer_ms) / 1000) as usize;
    let shared = RenderShared::new(spec.channels, wanted_frames.max(io_frames * BUFFER_COUNT));
    let buffer_frames = shared.capacity_frames() as u32;
    let period_frames = (buffer_frames / BUFFER_COUNT as u32).max(1);
    let mut renderer = Renderer::new(Arc::clone(&shared), dop);
    let mut io_proc = IoProc::new(device.id, stream_index, Box::new(move |out, channels| renderer.render(out, channels)))?;
    io_proc.start()?;
    if !wait_for(SETTLE, || shared.callbacks() > 0) {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "le périphérique ne démarre pas"));
    }
    // 6. Ce qui est réellement en place après le démarrage.
    let physical = physical_format(stream).ok();
    let rate_confirmed = rate_applied() && physical.is_some_and(|format| format.has_rate(rate));
    let verdict = bit_perfect_verdict(&ExclusiveCheck {
        source: spec.format,
        hog: true,
        rate_confirmed,
        physical: physical.as_ref(),
    });
    if dop && let Err(reason) = &verdict {
        return Err(output_unsupported(format!("DoP non garanti : {reason}")));
    }
    let mut notes = vec![match &physical {
        Some(format) => format!("hog mode, format physique {}", format.describe()),
        None => "hog mode".to_string(),
    }];
    match &verdict {
        Ok(()) => notes.push("Float32 du HAL exact jusqu'à 24 bits".into()),
        Err(reason) => notes.push(format!("non bit-perfect : {reason}")),
    }
    let format = HardwareFormat {
        sample_rate: rate,
        channels: spec.channels,
        sample: HardwareSample::F32Le,
        valid_bits: 32,
        exclusive: true,
        bit_perfect: verdict.is_ok(),
        dop,
        period_frames,
        buffer_frames,
        note: Some(notes.join(" ; ")),
    };
    let staging = PeriodBuffer::new(spec, &format, period_frames as usize)?;
    Ok(CoreAudioExclusiveOutput {
        io_proc: Some(io_proc),
        settings: Some(settings),
        hog: Some(hog),
        device: device.id,
        samples: vec![0.0; period_frames as usize * usize::from(spec.channels)],
        shared,
        format,
        staging,
        state: OutputState::Stopped,
        primed: false,
        audio_frames: 0,
        timeout: Duration::from_millis(u64::from(buffer_ms) * 4 + 2000),
    })
}

/// Sortie exclusive : `write` remplit une file sans verrou que l'IOProc vide au rythme du DAC.
pub struct CoreAudioExclusiveOutput {
    // Ordre de libération : IOProc arrêté, réglages d'origine remis, puis hog mode rendu.
    io_proc: Option<IoProc>,
    settings: Option<DeviceSettings>,
    hog: Option<HogMode>,
    device: u32,
    shared: Arc<RenderShared>,
    /// Période convertie en f32 avant d'entrer dans la file (allouée à l'ouverture).
    samples: Vec<f32>,
    format: HardwareFormat,
    staging: PeriodBuffer,
    state: OutputState,
    /// Au moins une période confiée depuis l'ouverture, le dernier vidage ou la dernière fin.
    primed: bool,
    /// Trames de musique confiées à la file (sans le silence de fin).
    audio_frames: u64,
    timeout: Duration,
}

impl CoreAudioExclusiveOutput {
    fn ensure_open(&self) -> io::Result<()> {
        if self.state == OutputState::Closed {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "Sortie audio fermée"));
        }
        Ok(())
    }

    fn start_consuming(&mut self) {
        self.shared.set_consuming(true);
        if self.state != OutputState::Paused {
            self.state = OutputState::Playing;
        }
    }

    /// Attend `done` en surveillant l'IOProc : erreur si le périphérique disparaît ou se tait.
    fn wait(&self, what: &str, mut done: impl FnMut(&RenderShared) -> bool) -> io::Result<()> {
        let start = Instant::now();
        let mut callbacks = self.shared.callbacks();
        let mut progress = start;
        loop {
            if done(&self.shared) {
                return Ok(());
            }
            let now = self.shared.callbacks();
            if now != callbacks {
                callbacks = now;
                progress = Instant::now();
            } else if progress.elapsed() >= STALL && !device_is_alive(self.device) {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "Périphérique audio débranché"));
            }
            if start.elapsed() >= self.timeout {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{what} : délai dépassé")));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Confie la période en attente à la file ; `audio` = trames de musique qu'elle contient.
    fn push_period(&mut self, audio: usize) -> io::Result<()> {
        let frames = self.staging.frames();
        if frames == 0 {
            return Ok(());
        }
        if self.shared.free_frames() < frames {
            // File pleine : la lecture peut commencer (sauf en pause).
            if !self.shared.is_consuming() && self.state != OutputState::Paused {
                self.start_consuming();
            }
            self.wait("Écriture vers CoreAudio", |shared| shared.free_frames() >= frames)?;
        }
        let samples = &mut self.samples[..frames * usize::from(self.format.channels)];
        for (sample, bytes) in samples.iter_mut().zip(self.staging.filled_bytes().as_chunks::<4>().0) {
            *sample = f32::from_le_bytes(*bytes);
        }
        self.shared.push_frames(samples);
        self.staging.clear();
        self.primed = true;
        self.audio_frames += audio as u64;
        Ok(())
    }
}

impl AudioOutput for CoreAudioExclusiveOutput {
    fn set_dither(&mut self, enabled: bool) {
        // Sans effet vers du flottant ; gardé pour le contrat.
        self.staging.set_dither(enabled);
    }

    fn format(&self) -> &HardwareFormat {
        &self.format
    }

    fn state(&self) -> OutputState {
        self.state
    }

    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        self.ensure_open()?;
        if self.staging.is_full() {
            let frames = self.staging.frames();
            self.push_period(frames)?;
        }
        let consumed = self.staging.fill(block, offset)?;
        if self.staging.is_full() {
            let frames = self.staging.frames();
            self.push_period(frames)?;
        }
        Ok(consumed)
    }

    fn drain(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if !self.staging.is_empty() {
            let audio = self.staging.frames();
            self.staging.pad_with_silence();
            self.push_period(audio)?;
        }
        if !self.primed {
            return Ok(());
        }
        self.shared.set_consuming(true);
        self.wait("Fin de lecture", |shared| shared.queued_frames() == 0)?;
        // Deux appels de plus : la dernière trame a quitté le tampon de l'IOProc.
        let target = self.shared.callbacks() + 2;
        self.wait("Fin de lecture", |shared| shared.callbacks() >= target)?;
        // L'IOProc joue désormais du silence (DoP en DoP) ; l'horloge reste figée.
        self.shared.set_consuming(false);
        self.primed = false;
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        // Le périphérique continue de tourner en silence : pas de reverrouillage à la reprise.
        self.shared.set_consuming(false);
        self.state = OutputState::Paused;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.state = if self.primed { OutputState::Playing } else { OutputState::Stopped };
        if self.primed {
            self.shared.set_consuming(true);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        let epoch = self.shared.request_flush();
        self.staging.reset();
        self.primed = false;
        self.audio_frames = 0;
        if self.state != OutputState::Paused {
            self.state = OutputState::Stopped;
        }
        // L'IOProc abandonne la file et remet son compteur à zéro au prochain appel.
        self.wait("Vidage", |shared| shared.flush_done(epoch))
    }

    fn played_frames(&self) -> io::Result<u64> {
        Ok(self.shared.rendered_frames().min(self.audio_frames))
    }

    fn latency_frames(&self) -> io::Result<u64> {
        let queued = self.audio_frames + self.staging.frames() as u64;
        Ok(queued.saturating_sub(self.played_frames()?))
    }

    fn close(&mut self) -> io::Result<()> {
        if self.state == OutputState::Closed {
            return Ok(());
        }
        self.state = OutputState::Closed;
        self.shared.set_consuming(false);
        // Un peu de silence avant l'arrêt : le DAC quitte le DSD proprement, pas de claquement.
        let target = self.shared.callbacks() + 2;
        let settle = if self.format.dop { Duration::from_millis(60) } else { Duration::ZERO };
        let start = Instant::now();
        wait_for(Duration::from_millis(200), || self.shared.callbacks() >= target && start.elapsed() >= settle);
        let result = self.io_proc.as_mut().map_or(Ok(()), IoProc::stop);
        self.io_proc = None;
        self.settings = None;
        self.hog = None;
        result
    }
}

impl Drop for CoreAudioExclusiveOutput {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

// --- Partagé (AudioQueue) ------------------------------------------------------------------

/// `set_rate` : régler au moins la fréquence nominale sur celle du fichier (repli d'un
/// exclusif refusé, sans erreur si le périphérique la refuse aussi).
fn open_shared(
    spec: AudioSpec,
    device: Option<&DeviceInfo>,
    options: &OutputOptions,
    set_rate: bool,
    fallback_note: Option<String>,
) -> io::Result<Box<dyn AudioOutput>> {
    let rate = spec.sample_rate;
    let mut notes: Vec<String> = fallback_note.into_iter().collect();
    if let Some(device) = device {
        if set_rate {
            match set_nominal_rate(device.id, f64::from(rate)) {
                Ok(()) => notes.push(format!("fréquence du périphérique réglée sur {rate} Hz")),
                Err(error) => notes.push(format!("fréquence inchangée : {error}")),
            }
        }
        match nominal_rate(device.id) {
            Ok(current) if current as u32 == rate => notes.push("mixeur CoreAudio flottant, même fréquence".into()),
            Ok(current) => notes.push(format!("rééchantillonné par CoreAudio vers {current} Hz")),
            Err(_) => {}
        }
    }
    let buffer_ms = if options.buffer_ms > 0 { options.buffer_ms } else { DEFAULT_BUFFER_MS };
    let period_frames = (u64::from(rate) * u64::from(buffer_ms) / 1000 / BUFFER_COUNT as u64).max(64) as u32;
    let format = HardwareFormat {
        sample_rate: rate,
        channels: spec.channels,
        sample: HardwareSample::F32Le,
        valid_bits: 32,
        exclusive: false,
        bit_perfect: false,
        dop: false,
        period_frames,
        buffer_frames: period_frames * BUFFER_COUNT as u32,
        note: (!notes.is_empty()).then(|| notes.join(" ; ")),
    };
    let frame_bytes = 4 * u32::from(spec.channels);
    let queue = AudioQueue::new(
        QueueFormat { sample_rate: rate, channels: spec.channels, bytes_per_sample: 4, float: true },
        device.map(|device| device.uid.as_str()),
        BUFFER_COUNT,
        period_frames * frame_bytes,
    )?;
    let staging = PeriodBuffer::new(spec, &format, period_frames as usize)?;
    let timeout = Duration::from_millis(u64::from(buffer_ms) * 4 + 2000);
    Ok(Box::new(CoreAudioOutput {
        queue,
        format,
        staging,
        state: OutputState::Stopped,
        running: false,
        primed: false,
        audio_frames: 0,
        drained_at: None,
        timeout,
    }))
}

pub struct CoreAudioOutput {
    queue: AudioQueue,
    format: HardwareFormat,
    staging: PeriodBuffer,
    state: OutputState,
    running: bool,
    /// Au moins un tampon confié depuis l'ouverture ou le dernier vidage.
    primed: bool,
    audio_frames: u64,
    /// Position figée après une fin de lecture (la file arrêtée n'a plus d'horloge).
    drained_at: Option<u64>,
    timeout: Duration,
}

impl CoreAudioOutput {
    fn start_queue(&mut self) -> io::Result<()> {
        self.queue.start()?;
        self.running = true;
        if self.state != OutputState::Paused {
            self.state = OutputState::Playing;
        }
        Ok(())
    }

    fn push_period(&mut self, audio: usize) -> io::Result<()> {
        if self.staging.is_empty() {
            return Ok(());
        }
        if self.queue.free_count() == 0 {
            // Tous les tampons sont pleins : la lecture peut commencer.
            if !self.running {
                self.start_queue()?;
            }
            if !self.queue.wait_free(self.timeout) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "CoreAudio ne rend plus de tampons (délai dépassé)"));
            }
        }
        self.queue.enqueue(self.staging.filled_bytes())?;
        self.staging.clear();
        self.primed = true;
        self.drained_at = None;
        self.audio_frames += audio as u64;
        Ok(())
    }

    fn ensure_open(&self) -> io::Result<()> {
        if self.state == OutputState::Closed {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "Sortie audio fermée"));
        }
        Ok(())
    }
}

impl AudioOutput for CoreAudioOutput {
    fn set_dither(&mut self, enabled: bool) {
        self.staging.set_dither(enabled);
    }

    fn format(&self) -> &HardwareFormat {
        &self.format
    }

    fn state(&self) -> OutputState {
        self.state
    }

    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        self.ensure_open()?;
        let consumed = self.staging.fill(block, offset)?;
        if self.staging.is_full() {
            let frames = self.staging.frames();
            self.push_period(frames)?;
        }
        Ok(consumed)
    }

    fn drain(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if !self.staging.is_empty() {
            let audio = self.staging.frames();
            self.staging.pad_with_silence();
            self.push_period(audio)?;
        }
        if !self.primed {
            return Ok(());
        }
        if !self.running {
            self.start_queue()?;
        }
        self.queue.flush_pending()?;
        if !self.queue.wait_all_free(self.timeout) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "CoreAudio n'a pas fini de jouer (délai dépassé)"));
        }
        self.drained_at = Some(self.audio_frames);
        self.queue.stop_and_reset()?;
        self.running = false;
        self.primed = false;
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if self.running {
            self.queue.pause()?;
            self.running = false;
        }
        self.state = OutputState::Paused;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.state = if self.primed { OutputState::Playing } else { OutputState::Stopped };
        if self.primed && !self.running {
            self.start_queue()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.queue.stop_and_reset()?;
        self.running = false;
        self.primed = false;
        self.staging.reset();
        self.audio_frames = 0;
        self.drained_at = None;
        if self.state != OutputState::Paused {
            self.state = OutputState::Stopped;
        }
        Ok(())
    }

    fn played_frames(&self) -> io::Result<u64> {
        if let Some(frames) = self.drained_at {
            return Ok(frames);
        }
        // Horloge de la file : repart de zéro à chaque arrêt (vidage, fin de lecture).
        let frames = self.queue.sample_time().unwrap_or(0.0) as u64;
        Ok(frames.min(self.audio_frames))
    }

    fn latency_frames(&self) -> io::Result<u64> {
        let queued = self.audio_frames + self.staging.frames() as u64;
        Ok(queued.saturating_sub(self.played_frames()?))
    }

    fn close(&mut self) -> io::Result<()> {
        if self.state == OutputState::Closed {
            return Ok(());
        }
        self.state = OutputState::Closed;
        self.running = false;
        self.queue.stop_and_reset()
    }
}

impl Drop for CoreAudioOutput {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Diagnostic manuel : `cargo test --lib coreaudio_capabilities -- --ignored --nocapture`.
    /// Fréquences déclarées, formats physiques et porteurs DoP accessibles, par sortie.
    #[test]
    #[ignore = "dépend des cartes son de la machine"]
    fn coreaudio_capabilities() {
        for device in output_devices().unwrap() {
            let rates = available_nominal_rates(device.id).unwrap_or_default();
            println!(
                "\n{} ({}) : canaux {:?}, fréquence {:?}, hog {:?}, tampon IOProc {:?}",
                device.name,
                device.uid,
                output_stream_channels(device.id),
                nominal_rate(device.id),
                hog_owner(device.id),
                buffer_frame_size(device.id)
            );
            println!("  fréquences déclarées : {}", describe_rates(&rates));
            for stream in output_streams(device.id).unwrap_or_default() {
                println!("  flux {stream} : physique {:?}", physical_format(stream).map(|format| format.describe()));
                println!("    virtuel {:?}", virtual_format(stream).map(|format| format.describe()));
                for ranged in available_physical_formats(stream).unwrap_or_default() {
                    println!(
                        "    disponible : {} (drapeaux {:#x}, {} octets/trame) de {:.0} à {:.0} Hz",
                        ranged.format.describe(),
                        ranged.format.format_flags,
                        ranged.format.bytes_per_frame,
                        ranged.rate_min,
                        ranged.rate_max
                    );
                }
            }
            for (label, dsd) in [("DSD64", 2_822_400u32), ("DSD128", 5_644_800), ("DSD256", 11_289_600)] {
                let carrier = dsd / 16;
                let ok = if rate_declared(&rates, carrier) { "oui" } else { "non" };
                println!("  {label} en DoP (porteur {carrier} Hz) : {ok}");
            }
        }
    }
}
