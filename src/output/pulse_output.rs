//! Sortie Linux vers une sortie du serveur son (PulseAudio, ou PipeWire par pipewire-pulse) :
//! un sink précis (casque Bluetooth, HDMI…) en mode partagé. Le serveur mélange et
//! convertit : rien n'y est bit-perfect.

use super::audio_output::{AudioOutput, HardwareFormat, OutputState, output_unsupported};
use super::format_candidates::sample_candidates;
use super::period_buffer::PeriodBuffer;
use super::pulse_ffi::{PlaybackStream, SampleSpec};
use super::pulse_plan::{pulse_format, pulse_positions};
use crate::decoder::{AudioBlock, AudioSpec, SampleFormat};
use std::io;
use std::time::Duration;

pub(super) struct PulseOutput {
    stream: PlaybackStream,
    format: HardwareFormat,
    staging: PeriodBuffer,
    state: OutputState,
    frame_bytes: usize,
    /// Trames remises au serveur (silence de fin compris) depuis le dernier vidage.
    device_frames: u64,
    /// Dont trames de musique.
    audio_frames: u64,
}

impl PulseOutput {
    /// `sink` : nom du sink (`None` : celui par défaut). `note` : raison d'un repli, en tête.
    pub fn open(sink: Option<&str>, spec: AudioSpec, buffer_us: u32, note: Option<String>) -> io::Result<Self> {
        if spec.format == SampleFormat::Dsd {
            return Err(output_unsupported("DSD en DoP impossible via le serveur son : convertir en PCM"));
        }
        let candidate = sample_candidates(&spec, true)
            .into_iter()
            .next()
            .ok_or_else(|| output_unsupported("Aucun format de sortie possible"))?;
        let channels = u8::try_from(spec.channels).map_err(|_| output_unsupported("Trop de canaux pour le serveur son"))?;
        let frame_bytes = candidate.sample.bytes() * usize::from(spec.channels);
        let target_frames = u64::from(spec.sample_rate) * u64::from(buffer_us) / 1_000_000;
        let target_bytes = u32::try_from(target_frames.max(1) * frame_bytes as u64).unwrap_or(u32::MAX);
        let pulse_spec = SampleSpec { format: pulse_format(candidate.sample), rate: spec.sample_rate, channels };
        let stream = PlaybackStream::open(sink, pulse_spec, &pulse_positions(spec.channels), target_bytes)?;
        let buffer_frames = (stream.buffer.tlength as usize / frame_bytes).max(1);
        // Une écriture par demande du serveur, au plus un quart du tampon.
        let request = if stream.buffer.minreq == u32::MAX { 0 } else { stream.buffer.minreq as usize / frame_bytes };
        let period_frames = if request > 0 { request.min(buffer_frames / 4).max(1) } else { (buffer_frames / 4).max(1) };
        let mut parts: Vec<String> = note.into_iter().collect();
        parts.push(format!("serveur son « {} » : conversion possible", sink.unwrap_or("par défaut")));
        let format = HardwareFormat {
            sample_rate: spec.sample_rate,
            channels: spec.channels,
            sample: candidate.sample,
            valid_bits: candidate.valid_bits,
            exclusive: false,
            bit_perfect: false,
            dop: false,
            period_frames: period_frames as u32,
            buffer_frames: buffer_frames as u32,
            note: Some(parts.join(" ; ")),
        };
        let staging = PeriodBuffer::new(spec, &format, period_frames)?;
        Ok(Self { stream, format, staging, state: OutputState::Stopped, frame_bytes, device_frames: 0, audio_frames: 0 })
    }

    fn push_period(&mut self, audio: usize) -> io::Result<()> {
        if self.staging.is_empty() {
            return Ok(());
        }
        self.stream.write_all(self.staging.filled_bytes(), self.frame_bytes)?;
        self.device_frames += self.staging.frames() as u64;
        self.audio_frames += audio as u64;
        self.staging.clear();
        if self.state == OutputState::Stopped {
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

    /// Trames écrites pas encore entendues ; sans mesure du serveur, un tampon plein.
    fn pending_frames(&self) -> u64 {
        match self.stream.latency() {
            Some(latency) => (latency.as_micros() * u128::from(self.format.sample_rate) / 1_000_000) as u64,
            None => u64::from(self.format.buffer_frames),
        }
    }
}

impl AudioOutput for PulseOutput {
    fn format(&self) -> &HardwareFormat {
        &self.format
    }

    fn state(&self) -> OutputState {
        self.state
    }

    fn set_dither(&mut self, enabled: bool) {
        self.staging.set_dither(enabled);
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
        let buffered = Duration::from_secs_f64(f64::from(self.format.buffer_frames) / f64::from(self.format.sample_rate.max(1)));
        self.stream.drain(buffered + Duration::from_secs(3))?;
        self.state = OutputState::Stopped;
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.stream.cork(true)?;
        self.state = OutputState::Paused;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.stream.cork(false)?;
        self.state = if self.device_frames > 0 { OutputState::Playing } else { OutputState::Stopped };
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        self.stream.flush()?;
        self.staging.reset();
        self.device_frames = 0;
        self.audio_frames = 0;
        if self.state != OutputState::Paused {
            self.state = OutputState::Stopped;
        }
        Ok(())
    }

    fn played_frames(&self) -> io::Result<u64> {
        Ok(self.device_frames.saturating_sub(self.pending_frames()).min(self.audio_frames))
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
        let _ = self.stream.flush();
        Ok(())
    }
}
