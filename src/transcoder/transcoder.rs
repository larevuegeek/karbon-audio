//! Chaîne de transcodage exposée comme un flux d'octets (`Read`) : décodeur → (DSD → PCM)
//! → (rééchantillonnage) → profondeur visée → encodeur FLAC ou WAVE ; ou, avec perte,
//! → (réduction en stéréo) → encodeur AAC-LC au débit visé.
//!
//! Sans changement de fréquence ni réduction de profondeur, les entiers passent tels quels
//! en FLAC ou WAVE : le résultat est bit-perfect. Le flux peut être servi en HTTP au fil de l'eau ; pour un
//! fichier, `final_header` donne l'en-tête définitif (tailles, MD5) à réécrire à la fin.

use super::dsd_to_pcm::DsdToPcm;
use super::sample_quantizer::SampleQuantizer;
use crate::decoder::{AudioDecoder, AudioPlanes, SampleFormat};
use crate::dsp::{downmix_stereo, stereo_coefficients};
use crate::encoder::aac::{AacEncoder, AacEncoderSettings};
use crate::encoder::flac::{FlacEncoder, FlacEncoderSettings};
use crate::encoder::{WavSampleFormat, wav_header, write_wav_int};
use crate::resampler::AudioResampler;
use std::io::{self, Read};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscodeContainer {
    Flac,
    Wav,
    /// AAC-LC en trames ADTS, avec perte : une ou deux voies (le multicanal est réduit en
    /// stéréo), à une fréquence AAC (`encoder::aac::supported_sample_rate`).
    Aac,
}

impl TranscodeContainer {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Flac => "audio/flac",
            Self::Wav => "audio/wav",
            Self::Aac => "audio/aac",
        }
    }

    /// Codage avec perte : la profondeur n'a pas de sens, le débit en a un.
    pub fn is_lossy(self) -> bool {
        self == Self::Aac
    }
}

/// Débit AAC par défaut en stéréo (96 kbit/s en mono).
pub const DEFAULT_AAC_BITRATE: u32 = 160_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscodeOptions {
    pub container: TranscodeContainer,
    /// Fréquence de sortie ; `None` : celle de la source (88 200 Hz pour du DSD).
    pub sample_rate: Option<u32>,
    /// Profondeur de sortie (8 à 32) ; `None` : celle de la source (24 bits pour flottant et DSD).
    pub bits: Option<u8>,
    /// Débit d'un codage avec perte (bits par seconde) ; `None` : `DEFAULT_AAC_BITRATE`.
    pub bitrate: Option<u32>,
}

impl TranscodeOptions {
    pub fn new(container: TranscodeContainer) -> Self {
        Self {
            container,
            sample_rate: None,
            bits: None,
            bitrate: None,
        }
    }
}

enum Encoder {
    Flac(FlacEncoder),
    Wav { bits: u8, data_len: u64 },
    /// `downmix` : coefficients de réduction en stéréo d'une source multicanal.
    Aac { encoder: AacEncoder, downmix: Option<Vec<(f32, f32)>>, stereo: [Vec<f32>; 2] },
}

pub struct Transcoder {
    decoder: Box<dyn AudioDecoder>,
    channels: usize,
    source_format: SampleFormat,
    sample_rate: u32,
    dsd: Option<DsdToPcm>,
    resampler: Option<AudioResampler>,
    quantizer: SampleQuantizer,
    encoder: Encoder,
    output: Vec<u8>,
    position: usize,
    finished: bool,
    // Tampons réutilisés.
    floats: Vec<Vec<f32>>,
    resampled: Vec<Vec<f32>>,
    converted: Vec<Vec<i32>>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl Transcoder {
    pub fn new(decoder: Box<dyn AudioDecoder>, options: TranscodeOptions) -> io::Result<Self> {
        let spec = decoder.spec();
        let channels = usize::from(spec.channels);
        let dsd = match spec.format {
            SampleFormat::Dsd => Some(DsdToPcm::new(spec.sample_rate, channels)?),
            _ => None,
        };
        let pcm_rate = dsd.as_ref().map_or(spec.sample_rate, DsdToPcm::output_rate);
        let default_rate = if dsd.is_some() { 88_200 } else { spec.sample_rate };
        let sample_rate = options.sample_rate.unwrap_or(default_rate);
        let bits = options.bits.unwrap_or(match spec.format {
            SampleFormat::Int { bits } => bits,
            _ => 24,
        });
        if !(8..=32).contains(&bits) || sample_rate == 0 {
            return Err(invalid("Profondeur ou fréquence de sortie invalide"));
        }
        let resampler = (sample_rate != pcm_rate).then(|| AudioResampler::new(pcm_rate, sample_rate, channels));

        // Durée estimée en sortie, écrite dans l'en-tête du flux (corrigée à la fin pour un fichier).
        let total_frames = decoder.total_frames().map(|frames| {
            let source_rate = u64::from(spec.sample_rate);
            frames * u64::from(sample_rate) / source_rate.max(1)
        });

        let mut output = Vec::new();
        let encoder = match options.container {
            TranscodeContainer::Flac => {
                let mut settings = FlacEncoderSettings::new(sample_rate, spec.channels, bits);
                settings.total_frames = total_frames;
                let encoder = FlacEncoder::new(settings)?;
                output.extend_from_slice(&encoder.header());
                Encoder::Flac(encoder)
            }
            TranscodeContainer::Wav => {
                // Taille inconnue tant que le flux n'est pas fini : 0xFFFFFFFF, lu jusqu'à la fin.
                output.extend_from_slice(&wav_header(sample_rate, spec.channels, WavSampleFormat::Int { bits }, None));
                Encoder::Wav { bits, data_len: 0 }
            }
            TranscodeContainer::Aac => {
                let downmix = (channels > 2).then(|| stereo_coefficients(channels));
                let voices = channels.min(2) as u16;
                let default = if voices == 1 { 96_000 } else { DEFAULT_AAC_BITRATE };
                let bitrate = options.bitrate.unwrap_or(default);
                let encoder = AacEncoder::new(AacEncoderSettings::new(sample_rate, voices, bitrate))?;
                Encoder::Aac { encoder, downmix, stereo: [Vec::new(), Vec::new()] }
            }
        };

        Ok(Self {
            decoder,
            channels,
            source_format: spec.format,
            sample_rate,
            dsd,
            resampler,
            quantizer: SampleQuantizer::new(bits),
            encoder,
            output,
            position: 0,
            finished: false,
            floats: vec![Vec::new(); channels],
            resampled: vec![Vec::new(); channels],
            converted: vec![Vec::new(); channels],
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn bits(&self) -> u8 {
        self.quantizer.bits()
    }

    /// En-tête définitif après la fin du flux : (position, octets) à réécrire dans un fichier.
    pub fn final_header(&mut self) -> Option<(u64, Vec<u8>)> {
        if !self.finished {
            return None;
        }
        match &mut self.encoder {
            Encoder::Flac(encoder) => Some((8, encoder.finished_stream_info().to_vec())),
            Encoder::Wav { bits, data_len } => Some((
                0,
                wav_header(self.sample_rate, self.channels as u16, WavSampleFormat::Int { bits: *bits }, Some(*data_len)),
            )),
            // ADTS : chaque trame porte sa taille, rien à réécrire.
            Encoder::Aac { .. } => None,
        }
    }

    /// Nombre de voies du flux produit (le multicanal est réduit en stéréo pour l'AAC).
    pub fn output_channels(&self) -> u16 {
        match &self.encoder {
            Encoder::Aac { encoder, .. } => encoder.settings().channels,
            _ => self.channels as u16,
        }
    }

    /// Produit le prochain lot d'octets encodés ; `false` quand tout est écrit.
    fn produce(&mut self) -> io::Result<bool> {
        if self.finished {
            return Ok(false);
        }
        self.output.clear();
        self.position = 0;
        let block = self.decoder.next_block()?;
        let Some(block) = block else {
            // Fin : vider le rééchantillonneur et l'encodeur.
            if let Some(resampler) = &mut self.resampler {
                for plane in &mut self.resampled {
                    plane.clear();
                }
                resampler.flush(&mut self.resampled);
                let resampled = std::mem::take(&mut self.resampled);
                self.encode_floats(&resampled)?;
                self.resampled = resampled;
            }
            match &mut self.encoder {
                Encoder::Flac(encoder) => encoder.finish(&mut self.output),
                Encoder::Aac { encoder, .. } => encoder.finish(&mut self.output),
                Encoder::Wav { .. } => {}
            }
            self.finished = true;
            return Ok(true);
        };

        let frames = block.frames;
        match block.planes {
            // Entiers sans changement de fréquence : chemin exact (bit-perfect si même profondeur).
            // L'AAC code des flottants : il prend le chemin suivant.
            AudioPlanes::Int(planes) if self.resampler.is_none() && !matches!(self.encoder, Encoder::Aac { .. }) => {
                let SampleFormat::Int { bits } = self.source_format else {
                    return Err(invalid("Format d'échantillons incohérent"));
                };
                let mut converted = std::mem::take(&mut self.converted);
                for (target, plane) in converted.iter_mut().zip(planes) {
                    self.quantizer.from_int(&plane[..frames], bits, target);
                }
                self.encode_ints(&converted)?;
                self.converted = converted;
            }
            AudioPlanes::Int(planes) => {
                let SampleFormat::Int { bits } = self.source_format else {
                    return Err(invalid("Format d'échantillons incohérent"));
                };
                let scale = 1.0 / (1u64 << (bits - 1)) as f32;
                for (target, plane) in self.floats.iter_mut().zip(planes) {
                    target.clear();
                    target.extend(plane[..frames].iter().map(|&value| value as f32 * scale));
                }
                self.resample_and_encode()?;
            }
            AudioPlanes::Float(planes) => {
                for (target, plane) in self.floats.iter_mut().zip(planes) {
                    target.clear();
                    target.extend_from_slice(&plane[..frames]);
                }
                self.resample_and_encode()?;
            }
            AudioPlanes::Dsd(planes) => {
                let bytes = frames / 8;
                let inputs: Vec<&[u8]> = planes.iter().map(|plane| &plane[..bytes]).collect();
                for target in &mut self.floats {
                    target.clear();
                }
                if let Some(converter) = &mut self.dsd {
                    converter.process(&inputs, &mut self.floats);
                }
                self.resample_and_encode()?;
            }
        }
        Ok(true)
    }

    fn resample_and_encode(&mut self) -> io::Result<()> {
        match &mut self.resampler {
            Some(resampler) => {
                for plane in &mut self.resampled {
                    plane.clear();
                }
                let inputs: Vec<&[f32]> = self.floats.iter().map(Vec::as_slice).collect();
                resampler.process(&inputs, &mut self.resampled);
                let resampled = std::mem::take(&mut self.resampled);
                self.encode_floats(&resampled)?;
                self.resampled = resampled;
            }
            None => {
                let floats = std::mem::take(&mut self.floats);
                self.encode_floats(&floats)?;
                self.floats = floats;
            }
        }
        Ok(())
    }

    fn encode_floats(&mut self, planes: &[Vec<f32>]) -> io::Result<()> {
        if let Encoder::Aac { encoder, downmix, stereo } = &mut self.encoder {
            let frames = planes.first().map_or(0, Vec::len);
            if frames == 0 {
                return Ok(());
            }
            return match downmix {
                Some(coefficients) => {
                    downmix_stereo(planes, frames, coefficients, stereo);
                    encoder.write(&[&stereo[0], &stereo[1]], &mut self.output)
                }
                None => {
                    let slices: Vec<&[f32]> = planes.iter().map(|plane| &plane[..frames]).collect();
                    encoder.write(&slices, &mut self.output)
                }
            };
        }
        let mut converted = std::mem::take(&mut self.converted);
        for (target, plane) in converted.iter_mut().zip(planes) {
            self.quantizer.from_float(plane, target);
        }
        let result = self.encode_ints(&converted);
        self.converted = converted;
        result
    }

    fn encode_ints(&mut self, planes: &[Vec<i32>]) -> io::Result<()> {
        let slices: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
        if slices.first().is_none_or(|plane| plane.is_empty()) {
            return Ok(());
        }
        match &mut self.encoder {
            Encoder::Flac(encoder) => encoder.write(&slices, &mut self.output),
            Encoder::Wav { bits, data_len } => {
                let before = self.output.len();
                write_wav_int(&slices, *bits, &mut self.output);
                *data_len += (self.output.len() - before) as u64;
                Ok(())
            }
            Encoder::Aac { .. } => Err(invalid("L'AAC code des échantillons flottants")),
        }
    }
}

impl Read for Transcoder {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.position >= self.output.len() {
            if !self.produce()? {
                return Ok(0);
            }
        }
        let count = buffer.len().min(self.output.len() - self.position);
        buffer[..count].copy_from_slice(&self.output[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

#[cfg(test)]
#[path = "transcoder_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "transcoder_corpus_tests.rs"]
mod corpus_tests;
