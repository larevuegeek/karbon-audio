//! Sortie Linux ALSA.
//!
//! - `hw:` : accès direct au convertisseur, sans conversion ni rééchantillonnage : seul un
//!   format natif est accepté (bit-perfect). Le périphérique est alors exclusif par nature.
//! - `plughw:` / `default` : la couche plug d'ALSA (ou PipeWire/PulseAudio derrière `default`)
//!   convertit format et fréquence si nécessaire.
//!
//! Les écritures sont bloquantes : `snd_pcm_writei` rend la main au rythme du matériel.

use super::alsa_ffi::{
    DeviceHint, FORMAT_FLOAT_LE, FORMAT_S16_LE, FORMAT_S24_3LE, FORMAT_S24_LE, FORMAT_S32_LE, PcmDevice,
    check_alsa, device_hints,
};
use super::audio_output::{
    AudioOutput, FallbackOutput, HardwareFormat, HardwareSample, OutputDevice, OutputFallback, OutputOptions, OutputState,
    output_unsupported,
};
use super::format_candidates::{SampleCandidate, hardware_rate, sample_candidates};
use super::output_details::{
    DeviceBus, OutputDeviceDetails, SINK_PREFIX, UsbStream, hw_card, parse_usb_stream, sound_server_bus, sound_server_card,
};
use super::period_buffer::PeriodBuffer;
use super::pulse_ffi::{Connection, sound_server};
use super::pulse_output::PulseOutput;
use super::pulse_plan::pulse_format_bits;
use crate::decoder::{AudioBlock, AudioSpec, SampleFormat};
use super::device_capabilities::DeviceCapabilities;
use std::io;

const DEFAULT_BUFFER_MS: u32 = 200;

pub fn list_devices() -> io::Result<Vec<OutputDevice>> {
    // Pas de libasound (conteneur, NAS) : aucune sortie, sans erreur.
    if check_alsa().is_err() {
        return Ok(Vec::new());
    }
    let hints = device_hints()?;
    Ok(hints
        .into_iter()
        .filter(|hint: &DeviceHint| hint.io.as_deref().is_none_or(|io| io == "Output") && hint.name != "null")
        .map(|hint| OutputDevice { is_default: hint.name == "default", name: hint_name(&hint), id: hint.name })
        .collect())
}

fn hint_name(hint: &DeviceHint) -> String {
    if hint.description.is_empty() { hint.name.clone() } else { hint.description.replace('\n', " — ") }
}

/// Sorties du serveur son (`sink:…`), puis cartes en accès direct (`hw:…`) ; `default`
/// seulement sans serveur son.
pub fn list_details() -> io::Result<Vec<OutputDeviceDetails>> {
    let mut list = Vec::new();
    let server = sound_server().ok();
    for sink in server.iter().flat_map(|server| &server.sinks) {
        let property = |key: &str| sink.property(key);
        let name = if sink.description.is_empty() { sink.name.clone() } else { sink.description.clone() };
        let is_default = server.as_ref().and_then(|server| server.default_sink.as_deref()) == Some(sink.name.as_str());
        let mut details = OutputDeviceDetails::new(format!("{SINK_PREFIX}{}", sink.name), name, is_default);
        details.manufacturer = property("device.vendor.name");
        details.adapter = property("alsa.card_name").or_else(|| property("api.alsa.card.name")).or_else(|| property("device.product.name"));
        details.bus = sound_server_bus(&sink.name, property);
        let card = sound_server_card(property);
        let usb_channels = card.and_then(|(card, _)| usb_stream(card)).map(|stream| stream.channels);
        details.max_channels = Some(u16::from(sink.spec.channels)).filter(|&channels| channels > 0).max(usb_channels);
        details.direct_id = card.map(|(card, device)| direct_name(card, device));
        list.push(details);
    }
    let sound_server_sinks = !list.is_empty();
    if check_alsa().is_err() {
        return Ok(list);
    }
    for hint in device_hints()? {
        if hint.io.as_deref().is_some_and(|io| io != "Output") {
            continue;
        }
        if hint.name.starts_with("hw:") {
            let card = card_number(&hint.name);
            let mut details = OutputDeviceDetails::new(hint.name.clone(), hint_name(&hint), false);
            details.adapter = hint.description.lines().next().and_then(|line| line.split(',').next()).map(str::trim).filter(|text| !text.is_empty()).map(str::to_string);
            details.bus = card.map(|card| {
                if is_usb(card) {
                    DeviceBus::Usb
                } else if hint.description.to_ascii_lowercase().contains("hdmi") {
                    DeviceBus::Hdmi
                } else {
                    DeviceBus::Internal
                }
            });
            details.max_channels = card.and_then(usb_stream).map(|stream| stream.channels);
            details.direct_id = Some(hint.name);
            list.push(details);
        } else if hint.name == "default" && !sound_server_sinks {
            list.push(OutputDeviceDetails::new(hint.name.clone(), hint_name(&hint), true));
        }
    }
    Ok(list)
}

/// Numéro de carte d'un nom `hw:` (`hw:1,0`, `hw:CARD=K7,DEV=0`, `hw:K7`).
fn card_number(name: &str) -> Option<u32> {
    let card = hw_card(name)?;
    if let Ok(number) = card.parse() {
        return Some(number);
    }
    // /proc/asound/K7 → card2
    let target = std::fs::read_link(format!("/proc/asound/{card}")).ok()?;
    target.file_name()?.to_str()?.strip_prefix("card")?.parse().ok()
}

/// Nom `hw:` stable d'une carte : son identifiant plutôt que son numéro.
fn direct_name(card: u32, device: u32) -> String {
    match std::fs::read_to_string(format!("/proc/asound/card{card}/id")) {
        Ok(id) if !id.trim().is_empty() => format!("hw:CARD={},DEV={device}", id.trim()),
        _ => format!("hw:{card},{device}"),
    }
}

fn is_usb(card: u32) -> bool {
    std::path::Path::new(&format!("/proc/asound/card{card}/usbid")).exists()
}

fn usb_stream(card: u32) -> Option<UsbStream> {
    parse_usb_stream(&std::fs::read_to_string(format!("/proc/asound/card{card}/stream0")).ok()?)
}

/// Échec d'un accès direct : erreur à rendre telle quelle, ou raison et note du repli partagé.
fn direct_failure(error: io::Error, name: &str, spec: AudioSpec, options: &OutputOptions) -> io::Result<(OutputFallback, String)> {
    if spec.format == SampleFormat::Dsd {
        return Err(output_unsupported(format!("DSD en DoP impossible sur {name} ({error}) : convertir le DSD en PCM")));
    }
    // Carte occupée : repli partagé, même en exclusif strict.
    if options.strict_exclusive && error.kind() != io::ErrorKind::ResourceBusy {
        return Err(output_unsupported(format!("accès direct refusé à {} Hz : {error}", spec.sample_rate)));
    }
    let fallback = match error.kind() {
        io::ErrorKind::ResourceBusy => OutputFallback::DeviceBusy,
        io::ErrorKind::NotFound => OutputFallback::NoDirectAccess,
        _ => OutputFallback::FormatRefused,
    };
    Ok((fallback, format!("accès direct refusé : {error}")))
}

/// Sortie du serveur son ; en exclusif ou en DSD, la carte `hw:` qui est derrière.
fn open_sink(sink: &str, spec: AudioSpec, options: &OutputOptions, buffer_us: u32) -> io::Result<Box<dyn AudioOutput>> {
    let info = Connection::open()?
        .sink(sink)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("Sortie « {sink} » introuvable")))?;
    let dsd = spec.format == SampleFormat::Dsd;
    let mut fallback = None;
    let mut note = None;
    if options.exclusive || dsd {
        match sound_server_card(|key| info.property(key)).map(|(card, device)| direct_name(card, device)) {
            Some(direct) => match open_direct(&direct, spec, buffer_us) {
                Ok(output) => return Ok(Box::new(output)),
                Err(error) => {
                    let (reason, text) = direct_failure(error, &direct, spec, options)?;
                    fallback = Some(reason);
                    note = Some(text);
                }
            },
            None if dsd => {
                return Err(output_unsupported(format!("DSD en DoP impossible via « {} » (pas d'accès direct) : convertir en PCM", info.description)));
            }
            None => {
                fallback = Some(OutputFallback::NoDirectAccess);
                note = Some(format!("« {} » n'a pas d'accès direct", info.description));
            }
        }
    }
    let output = PulseOutput::open(Some(sink), spec, buffer_us, note)?;
    Ok(FallbackOutput::wrap(Box::new(output), fallback, None))
}

pub fn open(spec: AudioSpec, device_id: Option<&str>, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    // Sans libasound : « Aucune sortie audio locale : libasound.so.2 introuvable ».
    let buffer_us = if options.buffer_ms > 0 { options.buffer_ms } else { DEFAULT_BUFFER_MS } * 1000;
    if let Some(sink) = device_id.and_then(|id| id.strip_prefix(SINK_PREFIX)) {
        return open_sink(sink, spec, options, buffer_us);
    }
    check_alsa()?;
    let dsd = spec.format == SampleFormat::Dsd;
    let name = match device_id {
        Some(id) => id.to_string(),
        // Exclusif sans périphérique désigné : la première carte en accès direct.
        None if options.exclusive || dsd => first_hw_device().unwrap_or_else(|| "default".into()),
        None => "default".into(),
    };
    let mut note = None;
    let mut fallback = None;
    if name.starts_with("hw:") {
        match open_direct(&name, spec, buffer_us) {
            Ok(output) => return Ok(Box::new(output)),
            Err(error) => {
                let (reason, text) = direct_failure(error, &name, spec, options)?;
                fallback = Some(reason);
                note = Some(text);
            }
        }
    } else if dsd {
        return Err(output_unsupported(format!(
            "DSD en DoP impossible via « {name} » (couche de conversion) : choisir un périphérique hw: ou convertir en PCM"
        )));
    } else if options.exclusive {
        fallback = Some(OutputFallback::NoDirectAccess);
        note = Some(format!("« {name} » n'est pas un accès direct (hw:)"));
    }
    // Repli avec conversion : plughw: pour la même carte, puis le périphérique par défaut.
    let mut candidates = Vec::new();
    match name.strip_prefix("hw:") {
        Some(card) => candidates.push(format!("plughw:{card}")),
        None => candidates.push(name.clone()),
    }
    if !candidates.iter().any(|candidate| candidate == "default") {
        candidates.push("default".into());
    }
    let mut last_error = None;
    for converted in candidates {
        match open_converted(&converted, spec, buffer_us, note.clone()) {
            Ok(output) => return Ok(FallbackOutput::wrap(Box::new(output), fallback, None)),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Aucune sortie audio locale")))
}

/// Formats acceptés en accès direct (`hw:`). Un autre périphérique passe par une couche
/// de conversion qui accepte tout : rien n'y est bit-perfect, la liste reste vide. Une
/// sortie du serveur son donne ceux de sa carte et le format de son mélangeur.
pub fn capabilities(device_id: Option<&str>) -> io::Result<DeviceCapabilities> {
    if let Some(sink) = device_id.and_then(|id| id.strip_prefix(SINK_PREFIX)) {
        let info = Connection::open()?
            .sink(sink)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("Sortie « {sink} » introuvable")))?;
        let direct = sound_server_card(|key| info.property(key)).map(|(card, device)| direct_name(card, device));
        let mut capabilities = match direct {
            Some(direct) if check_alsa().is_ok() => probe_direct(&direct).unwrap_or_default(),
            _ => DeviceCapabilities::default(),
        };
        capabilities.mix_rate = Some(info.spec.rate);
        capabilities.mix_bits = pulse_format_bits(info.spec.format);
        capabilities.mix_channels = Some(u16::from(info.spec.channels));
        return Ok(capabilities);
    }
    check_alsa()?;
    let name = match device_id {
        Some(id) => id.to_string(),
        None => first_hw_device().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Aucune carte en accès direct"))?,
    };
    if !name.starts_with("hw:") {
        return Ok(DeviceCapabilities::default());
    }
    probe_direct(&name)
}

/// Sonde une carte `hw:` ; tenue par le serveur son, une carte USB se lit dans /proc.
fn probe_direct(name: &str) -> io::Result<DeviceCapabilities> {
    match PcmDevice::open(name) {
        Ok(pcm) => Ok(DeviceCapabilities::probe(true, |rate, candidate| pcm.supports(alsa_format(candidate.sample), rate, 2))),
        Err(error) if error.kind() == io::ErrorKind::ResourceBusy => {
            card_number(name).and_then(usb_stream).map(|stream| stream.capabilities()).ok_or(error)
        }
        Err(error) => Err(error),
    }
}

fn first_hw_device() -> Option<String> {
    device_hints().ok()?.into_iter().map(|hint| hint.name).find(|name| name.starts_with("hw:"))
}

fn alsa_format(sample: HardwareSample) -> i32 {
    match sample {
        HardwareSample::S16Le => FORMAT_S16_LE,
        HardwareSample::S24Packed => FORMAT_S24_3LE,
        HardwareSample::S24In32Low => FORMAT_S24_LE,
        HardwareSample::S32Le => FORMAT_S32_LE,
        HardwareSample::F32Le => FORMAT_FLOAT_LE,
    }
}

/// Accès direct : premier format natif accepté, sans rééchantillonnage.
fn open_direct(name: &str, spec: AudioSpec, buffer_us: u32) -> io::Result<AlsaOutput> {
    let rate = hardware_rate(&spec);
    let mut last_error = None;
    for candidate in sample_candidates(&spec, true) {
        // Une configuration refusée laisse le flux dans un état indéfini : on le rouvre.
        let mut pcm = PcmDevice::open(name)?;
        match pcm.configure(alsa_format(candidate.sample), rate, spec.channels, false, buffer_us) {
            Ok(setup) => {
                let note = (!candidate.lossless).then(|| "conversion de résolution".to_string());
                return AlsaOutput::new(pcm, setup, spec, rate, candidate, true, candidate.lossless, note);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| output_unsupported(format!("aucun format natif accepté à {rate} Hz"))))
}

/// Accès avec conversion : le format natif du fichier, converti au besoin par ALSA.
fn open_converted(name: &str, spec: AudioSpec, buffer_us: u32, note: Option<String>) -> io::Result<AlsaOutput> {
    let candidate = sample_candidates(&spec, true)
        .into_iter()
        .next()
        .ok_or_else(|| output_unsupported("Aucun format de sortie possible"))?;
    let mut pcm = PcmDevice::open(name)?;
    let setup = pcm.configure(alsa_format(candidate.sample), spec.sample_rate, spec.channels, true, buffer_us)?;
    let mut parts: Vec<String> = note.into_iter().collect();
    parts.push(format!("« {name} » : conversion possible par ALSA"));
    AlsaOutput::new(pcm, setup, spec, spec.sample_rate, candidate, false, false, Some(parts.join(" ; ")))
}

pub struct AlsaOutput {
    pcm: PcmDevice,
    format: HardwareFormat,
    staging: PeriodBuffer,
    state: OutputState,
    can_pause: bool,
    /// Trames remises à ALSA (silence de fin compris) depuis le dernier vidage.
    device_frames: u64,
    /// Dont trames de musique.
    audio_frames: u64,
}

impl AlsaOutput {
    #[allow(clippy::too_many_arguments)]
    fn new(
        pcm: PcmDevice,
        setup: super::alsa_ffi::HwSetup,
        spec: AudioSpec,
        rate: u32,
        candidate: SampleCandidate,
        exclusive: bool,
        lossless: bool,
        note: Option<String>,
    ) -> io::Result<Self> {
        let format = HardwareFormat {
            sample_rate: rate,
            channels: spec.channels,
            sample: candidate.sample,
            valid_bits: candidate.valid_bits,
            exclusive,
            bit_perfect: exclusive && lossless,
            dop: spec.format == SampleFormat::Dsd,
            period_frames: setup.period_frames,
            buffer_frames: setup.buffer_frames,
            note,
        };
        let staging = PeriodBuffer::new(spec, &format, setup.period_frames as usize)?;
        Ok(Self {
            pcm,
            format,
            staging,
            state: OutputState::Stopped,
            can_pause: setup.can_pause,
            device_frames: 0,
            audio_frames: 0,
        })
    }

    fn push_period(&mut self, audio: usize) -> io::Result<()> {
        if self.staging.is_empty() {
            return Ok(());
        }
        let frame_bytes = self.format.sample.bytes() * usize::from(self.format.channels);
        self.pcm.write_all(self.staging.filled_bytes(), frame_bytes)?;
        self.device_frames += self.staging.frames() as u64;
        self.audio_frames += audio as u64;
        self.staging.clear();
        if self.state == OutputState::Stopped && self.pcm.is_running() {
            self.state = OutputState::Playing;
        }
        Ok(())
    }

    fn ensure_open(&self) -> io::Result<()> {
        if self.state == OutputState::Closed {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "Sortie audio fermée"));
        }
        Ok(())
    }
}

impl AudioOutput for AlsaOutput {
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
        // drain démarre le flux s'il attendait d'être plein, puis bloque jusqu'au silence.
        self.pcm.drain()?;
        self.pcm.prepare()?;
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if self.pcm.is_running() {
            if self.can_pause {
                self.pcm.pause(true)?;
            } else {
                // Matériel sans pause : on abandonne le tampon (au plus sa durée est sautée).
                let pending = self.pcm.delay()?;
                self.pcm.drop_pending()?;
                self.pcm.prepare()?;
                self.device_frames = self.device_frames.saturating_sub(pending);
                self.audio_frames = self.audio_frames.min(self.device_frames);
            }
        }
        self.state = OutputState::Paused;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if self.pcm.is_paused() {
            self.pcm.pause(false)?;
        }
        self.state = if self.pcm.is_running() { OutputState::Playing } else { OutputState::Stopped };
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.pcm.drop_pending()?;
        self.pcm.prepare()?;
        self.staging.reset();
        self.device_frames = 0;
        self.audio_frames = 0;
        if self.state != OutputState::Paused {
            self.state = OutputState::Stopped;
        }
        Ok(())
    }

    fn played_frames(&self) -> io::Result<u64> {
        let pending = self.pcm.delay()?;
        Ok(self.device_frames.saturating_sub(pending).min(self.audio_frames))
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
        self.pcm.drop_pending()
    }
}

impl Drop for AlsaOutput {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
