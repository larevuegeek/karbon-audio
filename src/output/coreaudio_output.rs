//! Sortie macOS CoreAudio, par une AudioQueue alimentée en flottant 32 bits.
//!
//! L'AudioQueue passe toujours par le mixeur flottant de CoreAudio : la sortie n'est donc
//! jamais annoncée bit-perfect. En mode « exclusif », on règle au moins la fréquence nominale
//! du périphérique sur celle du fichier pour éviter tout rééchantillonnage ; la conversion
//! entier → flottant est exacte jusqu'à 24 bits. Le DoP est impossible par ce chemin.

use super::audio_output::{
    AudioOutput, HardwareFormat, HardwareSample, OutputDevice, OutputOptions, OutputState, output_unsupported,
};
use super::coreaudio_ffi::{
    AudioQueue, QueueFormat, default_output_device, nominal_rate, output_devices, set_nominal_rate,
};
use super::period_buffer::PeriodBuffer;
use crate::decoder::{AudioBlock, AudioSpec, SampleFormat};
use std::io;
use std::time::Duration;

const DEFAULT_BUFFER_MS: u32 = 150;
const BUFFER_COUNT: usize = 3;

pub fn list_devices() -> io::Result<Vec<OutputDevice>> {
    let default = default_output_device().ok();
    Ok(output_devices()?
        .into_iter()
        .map(|device| OutputDevice { is_default: Some(device.id) == default, id: device.uid, name: device.name })
        .collect())
}

pub fn open(spec: AudioSpec, device_id: Option<&str>, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    if spec.format == SampleFormat::Dsd {
        return Err(output_unsupported(
            "DSD en DoP impossible via CoreAudio (mixeur flottant) : convertir le DSD en PCM",
        ));
    }
    let rate = spec.sample_rate;
    let devices = output_devices()?;
    let default = default_output_device().ok();
    let device = match device_id {
        Some(uid) => devices.iter().find(|device| device.uid == uid),
        None => devices.iter().find(|device| Some(device.id) == default),
    };
    let mut notes = Vec::new();
    if let Some(device) = device {
        if options.exclusive {
            match set_nominal_rate(device.id, f64::from(rate)) {
                Ok(()) => notes.push(format!("fréquence du périphérique réglée sur {rate} Hz")),
                Err(error) if options.strict_exclusive => {
                    return Err(output_unsupported(format!("fréquence {rate} Hz refusée par le périphérique : {error}")));
                }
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
