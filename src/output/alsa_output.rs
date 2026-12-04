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
    AudioOutput, HardwareFormat, HardwareSample, OutputDevice, OutputOptions, OutputState, output_unsupported,
};
use super::format_candidates::{SampleCandidate, hardware_rate, sample_candidates};
use super::period_buffer::PeriodBuffer;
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
        .map(|hint| OutputDevice {
            is_default: hint.name == "default",
            name: if hint.description.is_empty() { hint.name.clone() } else { hint.description.replace('\n', " — ") },
            id: hint.name,
        })
        .collect())
}

pub fn open(spec: AudioSpec, device_id: Option<&str>, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    // Sans libasound : « Aucune sortie audio locale : libasound.so.2 introuvable ».
    check_alsa()?;
    let dsd = spec.format == SampleFormat::Dsd;
    let name = match device_id {
        Some(id) => id.to_string(),
        // Exclusif sans périphérique désigné : la première carte en accès direct.
        None if options.exclusive || dsd => first_hw_device().unwrap_or_else(|| "default".into()),
        None => "default".into(),
    };
    let buffer_us = if options.buffer_ms > 0 { options.buffer_ms } else { DEFAULT_BUFFER_MS } * 1000;
    let mut note = None;
    if name.starts_with("hw:") {
        match open_direct(&name, spec, buffer_us) {
            Ok(output) => return Ok(Box::new(output)),
            Err(error) if dsd => {
                return Err(output_unsupported(format!(
                    "DSD en DoP impossible sur {name} ({error}) : convertir le DSD en PCM"
                )));
            }
            Err(error) if options.strict_exclusive => {
                return Err(output_unsupported(format!("accès direct refusé à {} Hz : {error}", spec.sample_rate)));
            }
            Err(error) => note = Some(format!("accès direct refusé : {error}")),
        }
    } else if dsd {
        return Err(output_unsupported(format!(
            "DSD en DoP impossible via « {name} » (couche de conversion) : choisir un périphérique hw: ou convertir en PCM"
        )));
    } else if options.exclusive {
        note = Some(format!("« {name} » n'est pas un accès direct (hw:)"));
    }
    // Repli avec conversion : plughw: pour la même carte, puis le périphérique par défaut.
    let mut fallbacks = Vec::new();
    match name.strip_prefix("hw:") {
        Some(card) => fallbacks.push(format!("plughw:{card}")),
        None => fallbacks.push(name.clone()),
    }
    if !fallbacks.iter().any(|fallback| fallback == "default") {
        fallbacks.push("default".into());
    }
    let mut last_error = None;
    for fallback in fallbacks {
        match open_converted(&fallback, spec, buffer_us, note.clone()) {
            Ok(output) => return Ok(Box::new(output)),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Aucune sortie audio locale")))
}

/// Formats acceptés en accès direct (`hw:`). Un autre périphérique passe par une couche
/// de conversion qui accepte tout : rien n'y est bit-perfect, la liste reste vide.
pub fn capabilities(device_id: Option<&str>) -> io::Result<DeviceCapabilities> {
    check_alsa()?;
    let name = match device_id {
        Some(id) => id.to_string(),
        None => first_hw_device().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Aucune carte en accès direct"))?,
    };
    if !name.starts_with("hw:") {
        return Ok(DeviceCapabilities::default());
    }
    let pcm = PcmDevice::open(&name)?;
    Ok(DeviceCapabilities::probe(true, |rate, candidate| pcm.supports(alsa_format(candidate.sample), rate, 2)))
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
