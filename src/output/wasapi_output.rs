//! Sortie Windows WASAPI, en mode événementiel.
//!
//! - Exclusif : le flux va droit au pilote, au format natif du fichier s'il l'accepte
//!   (bit-perfect). Le tampon fait une période ; WASAPI signale l'événement chaque fois
//!   qu'il faut déposer la suivante (double tampon géré par le système).
//! - Partagé : le mixeur Windows reçoit du flottant 32 bits à la fréquence du fichier et
//!   convertit vers son format interne (AUTOCONVERTPCM + rééchantillonneur du système).

use super::device_capabilities::DeviceCapabilities;
use super::audio_output::{
    AudioOutput, FallbackOutput, HardwareFormat, HardwareSample, OutputDevice, OutputFallback, OutputOptions, OutputState,
    output_unsupported,
};
use super::format_candidates::{
    SampleCandidate, alternate_channel_masks, channel_mask, hardware_rate, sample_candidates,
};
use super::output_details::{OutputDeviceDetails, windows_bus};
use super::period_buffer::PeriodBuffer;
use super::wasapi_ffi::{
    AudioClient, AudioClock, Device, DeviceEnumerator, Event, MixFormat, ProAudioPriority, RenderClient,
    STREAMFLAGS_AUTOCONVERTPCM, STREAMFLAGS_EVENTCALLBACK, STREAMFLAGS_SRC_DEFAULT_QUALITY, WaveFormat, endpoint_enumerator,
};
use crate::decoder::{AudioBlock, AudioSpec, SampleFormat};
use std::io;

/// Unités WASAPI : 100 ns.
const HNS_PER_SECOND: u64 = 10_000_000;
const HNS_PER_MS: i64 = 10_000;
/// Tampon partagé par défaut : assez pour absorber un décodage lent, assez court pour réagir.
const SHARED_BUFFER_MS: i64 = 100;

pub fn list_devices() -> io::Result<Vec<OutputDevice>> {
    let enumerator = DeviceEnumerator::new()?;
    let default_id = match enumerator.default_render_device()? {
        Some(device) => Some(device.id()?),
        None => None,
    };
    let mut list = Vec::new();
    for device in enumerator.render_devices()? {
        let id = device.id()?;
        let name = device.friendly_name().unwrap_or_default();
        list.push(OutputDevice { is_default: default_id.as_deref() == Some(id.as_str()), id, name });
    }
    Ok(list)
}

pub fn list_details() -> io::Result<Vec<OutputDeviceDetails>> {
    let enumerator = DeviceEnumerator::new()?;
    let default_id = match enumerator.default_render_device()? {
        Some(device) => Some(device.id()?),
        None => None,
    };
    let mut list = Vec::new();
    for device in enumerator.render_devices()? {
        let id = device.id()?;
        let is_default = default_id.as_deref() == Some(id.as_str());
        let mut details = OutputDeviceDetails::new(id.clone(), device.friendly_name().unwrap_or_default(), is_default);
        details.adapter = device.adapter_name();
        details.bus = windows_bus(endpoint_enumerator(&id).as_deref(), device.form_factor());
        details.max_channels = device.activate_audio_client().and_then(|client| client.mix_format()).ok().map(|mix| mix.channels);
        details.direct_id = Some(id);
        list.push(details);
    }
    Ok(list)
}

pub fn open(spec: AudioSpec, device_id: Option<&str>, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    let enumerator = DeviceEnumerator::new()?;
    let device = match device_id {
        Some(id) => enumerator.device(id)?,
        None => enumerator
            .default_render_device()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Aucune sortie audio locale"))?,
    };
    let priority = ProAudioPriority::enable();
    let dsd = spec.format == SampleFormat::Dsd;
    let mut fallback_note = None;
    let mut fallback = None;
    if options.exclusive || dsd {
        match open_exclusive(&device, spec, options) {
            Ok(mut output) => {
                output.priority = priority;
                return Ok(Box::new(output));
            }
            // DoP n'a pas de repli : le mixeur Windows détruirait les marqueurs.
            Err(error) if dsd => {
                return Err(output_unsupported(format!(
                    "DSD en DoP impossible sur ce périphérique ({error}) : convertir le DSD en PCM"
                )));
            }
            Err(error) if options.strict_exclusive && error.kind() == io::ErrorKind::Unsupported => return Err(error),
            Err(error) => {
                fallback = Some(OutputFallback::from_error(&error));
                fallback_note = Some(format!("exclusif refusé : {error}"));
            }
        }
    }
    let mut output = open_shared(&device, spec, options, fallback_note.clone()).map_err(|error| match &fallback_note {
        Some(note) => io::Error::new(error.kind(), format!("{note} ; repli partagé : {error}")),
        None => error,
    })?;
    output.priority = priority;
    Ok(FallbackOutput::wrap(Box::new(output), fallback, None))
}

/// Formats acceptés en exclusif (le pilote répond sans ouvrir de flux) et format du mixeur.
pub fn capabilities(device_id: Option<&str>) -> io::Result<DeviceCapabilities> {
    let enumerator = DeviceEnumerator::new()?;
    let device = match device_id {
        Some(id) => enumerator.device(id)?,
        None => enumerator
            .default_render_device()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Aucune sortie audio locale"))?,
    };
    let client = device.activate_audio_client()?;
    let mut capabilities = DeviceCapabilities::probe(false, |rate, candidate| {
        wave_variants(rate, 2, candidate).iter().any(|format| client.supports_exclusive(format))
    });
    if let Ok(mix) = client.mix_format() {
        capabilities.mix_rate = Some(mix.sample_rate);
        capabilities.mix_bits = u8::try_from(mix.bits).ok();
        capabilities.mix_channels = Some(mix.channels);
    }
    Ok(capabilities)
}

fn open_exclusive(device: &Device, spec: AudioSpec, options: &OutputOptions) -> io::Result<WasapiOutput> {
    let rate = hardware_rate(&spec);
    let probe = device.activate_audio_client()?;
    let (default_period, _) = probe.device_period()?;
    let period_hns = if options.buffer_ms > 0 { i64::from(options.buffer_ms) * HNS_PER_MS } else { default_period };
    let mut last_error = None;
    for candidate in sample_candidates(&spec, false) {
        // Le descripteur exact accepté par le pilote est celui qui ouvre le flux.
        let Some((index, format)) = wave_variants(rate, spec.channels, candidate)
            .into_iter()
            .enumerate()
            .find(|(_, format)| probe.supports_exclusive(format))
        else {
            continue;
        };
        match initialize_exclusive(device, &format, period_hns, rate) {
            Ok(client) => {
                let mut notes = Vec::new();
                if !candidate.lossless {
                    notes.push("conversion de résolution".to_string());
                }
                if index > 0 {
                    notes.push(format!("description du format adaptée au pilote ({})", format.layout()));
                }
                let note = (!notes.is_empty()).then(|| notes.join(" ; "));
                return WasapiOutput::new(client, spec, rate, candidate, true, candidate.lossless, note);
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => last_error = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        output_unsupported(format!("aucun format natif accepté à {rate} Hz, {} canaux", spec.channels))
    }))
}

/// Initialise un client exclusif ; si le pilote exige une période alignée sur sa taille de
/// bloc, recommence avec la durée qu'il propose (procédure documentée par Microsoft).
fn initialize_exclusive(device: &Device, format: &WaveFormat, period_hns: i64, rate: u32) -> io::Result<AudioClient> {
    let client = device.activate_audio_client()?;
    match client.initialize(true, STREAMFLAGS_EVENTCALLBACK, period_hns, period_hns, format) {
        Ok(()) => Ok(client),
        Err(error) if error.is_buffer_not_aligned() => {
            let frames = u64::from(client.buffer_size()?);
            let aligned = ((HNS_PER_SECOND * frames + u64::from(rate) / 2) / u64::from(rate)) as i64;
            drop(client);
            let client = device.activate_audio_client()?;
            client
                .initialize(true, STREAMFLAGS_EVENTCALLBACK, aligned, aligned, format)
                .map_err(|error| error.to_io("Mode exclusif (période alignée)"))?;
            Ok(client)
        }
        Err(error) => Err(error.to_io("Mode exclusif")),
    }
}

fn open_shared(device: &Device, spec: AudioSpec, options: &OutputOptions, note: Option<String>) -> io::Result<WasapiOutput> {
    let client = device.activate_audio_client()?;
    let mix = client.mix_format()?;
    let buffer_ms = if options.buffer_ms > 0 { i64::from(options.buffer_ms) } else { SHARED_BUFFER_MS };
    // Flottant : c'est le format de calcul du mixeur, et la conversion est exacte jusqu'à 24 bits.
    let candidate = SampleCandidate { sample: HardwareSample::F32Le, valid_bits: 32, lossless: false };
    let format = wave_format(spec.sample_rate, spec.channels, candidate);
    let flags = STREAMFLAGS_EVENTCALLBACK | STREAMFLAGS_AUTOCONVERTPCM | STREAMFLAGS_SRC_DEFAULT_QUALITY;
    client
        .initialize(false, flags, buffer_ms * HNS_PER_MS, 0, &format)
        .map_err(|error| error.to_io("Mode partagé"))?;
    let mut parts: Vec<String> = note.into_iter().collect();
    parts.push(describe_mixer(&mix, spec.sample_rate));
    WasapiOutput::new(client, spec, spec.sample_rate, candidate, false, false, Some(parts.join(" ; ")))
}

fn describe_mixer(mix: &MixFormat, rate: u32) -> String {
    let kind = if mix.float { "flottant" } else { "entier" };
    let resampling = if mix.sample_rate == rate { "même fréquence, volume système appliqué" } else { "rééchantillonné" };
    format!("mixeur Windows {} Hz {} bits {kind}, {} canaux : {resampling}", mix.sample_rate, mix.bits, mix.channels)
}

/// Descriptions d'un même format, de la plus standard à la plus tolérée. Les pilotes de DAC
/// USB n'acceptent pas tous le masque officiel : masques d'autres dispositions (5.1, 7.1),
/// masque nul, puis WAVEFORMATEX simple. Les échantillons envoyés restent identiques.
fn wave_variants(rate: u32, channels: u16, candidate: SampleCandidate) -> Vec<WaveFormat> {
    let standard = wave_format(rate, channels, candidate);
    let mut list = vec![standard];
    list.extend(alternate_channel_masks(channels).iter().map(|&mask| standard.with_mask(mask)));
    if channel_mask(channels) != 0 {
        list.push(standard.with_mask(0));
    }
    list.extend(standard.plain());
    list
}

fn wave_format(rate: u32, channels: u16, candidate: SampleCandidate) -> WaveFormat {
    WaveFormat::new(
        rate,
        channels,
        candidate.sample.bytes() as u16,
        u16::from(candidate.valid_bits),
        candidate.sample.is_float(),
        channel_mask(channels),
    )
}

pub struct WasapiOutput {
    // Ordre de destruction : services, client, puis l'événement que le client signale.
    render: RenderClient,
    clock: AudioClock,
    client: AudioClient,
    event: Event,
    priority: Option<ProAudioPriority>,
    format: HardwareFormat,
    staging: PeriodBuffer,
    state: OutputState,
    /// Le flux tourne (Start appelé, pas de Stop depuis).
    running: bool,
    /// Au moins une période déposée depuis l'ouverture ou le dernier flush.
    primed: bool,
    /// Trames de musique déposées dans le tampon matériel (sans le silence de fin).
    audio_frames: u64,
    /// Délai maximal d'attente d'un événement avant de déclarer le périphérique muet.
    timeout_ms: u32,
}

impl WasapiOutput {
    fn new(
        client: AudioClient,
        spec: AudioSpec,
        rate: u32,
        candidate: SampleCandidate,
        exclusive: bool,
        lossless: bool,
        note: Option<String>,
    ) -> io::Result<Self> {
        let event = Event::new()?;
        client.set_event(&event)?;
        let buffer_frames = client.buffer_size()?;
        let period_frames = if exclusive {
            buffer_frames
        } else {
            let (default_period, _) = client.device_period()?;
            let frames = (u64::from(rate) * default_period.max(0) as u64 / HNS_PER_SECOND) as u32;
            frames.clamp(1, (buffer_frames / 2).max(1))
        };
        let format = HardwareFormat {
            sample_rate: rate,
            channels: spec.channels,
            sample: candidate.sample,
            valid_bits: candidate.valid_bits,
            exclusive,
            bit_perfect: exclusive && lossless,
            dop: spec.format == SampleFormat::Dsd,
            period_frames,
            buffer_frames,
            note,
        };
        let staging = PeriodBuffer::new(spec, &format, period_frames as usize)?;
        let buffer_ms = (u64::from(buffer_frames) * 1000 / u64::from(rate.max(1))) as u32;
        Ok(Self {
            render: client.render_client()?,
            clock: client.clock()?,
            client,
            event,
            priority: None,
            format,
            staging,
            state: OutputState::Stopped,
            running: false,
            primed: false,
            audio_frames: 0,
            timeout_ms: (buffer_ms * 4).max(2000),
        })
    }

    fn start_stream(&mut self) -> io::Result<()> {
        self.client.start()?;
        self.running = true;
        if self.state != OutputState::Paused {
            self.state = OutputState::Playing;
        }
        Ok(())
    }

    fn wait_period(&self) -> io::Result<()> {
        if self.event.wait(self.timeout_ms)? {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::TimedOut, "Le périphérique ne réclame plus de données (délai dépassé)"))
        }
    }

    /// Remet la période en attente au matériel ; `audio` = trames de musique qu'elle contient.
    fn push_period(&mut self, audio: usize) -> io::Result<()> {
        let frames = self.staging.frames() as u32;
        if frames == 0 {
            return Ok(());
        }
        if self.format.exclusive {
            // Exclusif : la première période est déposée avant Start, les suivantes à chaque signal.
            if self.running {
                self.wait_period()?;
            } else if self.primed {
                self.start_stream()?;
                self.wait_period()?;
            }
        } else {
            loop {
                let free = self.format.buffer_frames.saturating_sub(self.client.current_padding()?);
                if free >= frames {
                    break;
                }
                // Tampon plein avant le démarrage : c'est le moment de lancer la lecture.
                if !self.running {
                    self.start_stream()?;
                }
                self.wait_period()?;
            }
        }
        self.render.write(frames, self.staging.filled_bytes())?;
        self.staging.clear();
        self.primed = true;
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

impl AudioOutput for WasapiOutput {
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
        if self.format.exclusive {
            // Une période de silence derrière la dernière, puis un signal : la dernière est jouée.
            self.staging.fill_silence();
            self.push_period(0)?;
            self.wait_period()?;
        } else {
            if !self.running {
                self.start_stream()?;
            }
            while self.client.current_padding()? > 0 {
                self.wait_period()?;
            }
        }
        self.client.stop()?;
        self.running = false;
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if self.running {
            self.client.stop()?;
            self.running = false;
        }
        self.state = OutputState::Paused;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.state = if self.primed { OutputState::Playing } else { OutputState::Stopped };
        if self.primed && !self.running {
            self.start_stream()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if self.running {
            self.client.stop()?;
            self.running = false;
        }
        self.client.reset()?;
        self.staging.reset();
        self.primed = false;
        self.audio_frames = 0;
        if self.state != OutputState::Paused {
            self.state = OutputState::Stopped;
        }
        Ok(())
    }

    fn played_frames(&self) -> io::Result<u64> {
        let (position, frequency) = self.clock.position()?;
        let frames = (u128::from(position) * u128::from(self.format.sample_rate) / u128::from(frequency)) as u64;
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
        self.priority = None;
        if self.running {
            self.running = false;
            self.client.stop()?;
        }
        Ok(())
    }
}

impl Drop for WasapiOutput {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
#[path = "wasapi_output_tests.rs"]
mod tests;
