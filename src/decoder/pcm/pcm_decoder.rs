//! Décodeur PCM non compressé (WAVE, AIFF/AIFC) : conversion des octets en plans.
//! Entiers rendus sans perte dans la taille de leur conteneur ; position = calcul direct.

use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, SampleFormat};
use crate::source::codec::pcm::{PcmEncoding, PcmLayout};
use std::io::{self, Read, SeekFrom};

/// Trames par bloc rendu : environ 340 ms à 48 kHz, 85 ms à 192 kHz.
const BLOCK_FRAMES: usize = 16_384;

pub struct PcmDecoder {
    source: Box<dyn ReadSeek>,
    layout: PcmLayout,
    spec: AudioSpec,
    /// Trame du prochain bloc.
    position: u64,
    total: u64,
    bytes: Vec<u8>,
    int_planes: Vec<Vec<i32>>,
    float_planes: Vec<Vec<f32>>,
}

impl PcmDecoder {
    pub(crate) fn new(mut source: Box<dyn ReadSeek>, layout: PcmLayout) -> io::Result<Self> {
        let format = match layout.encoding {
            PcmEncoding::Int { bytes, .. } => SampleFormat::Int { bits: bytes * 8 },
            PcmEncoding::Float { .. } => SampleFormat::Float,
            PcmEncoding::Alaw | PcmEncoding::Mulaw => SampleFormat::Int { bits: 16 },
        };
        source.seek(SeekFrom::Start(layout.data_offset))?;
        let channels = usize::from(layout.channels);
        let (int_planes, float_planes) = match format {
            SampleFormat::Float => (Vec::new(), vec![vec![0.0; BLOCK_FRAMES]; channels]),
            _ => (vec![vec![0; BLOCK_FRAMES]; channels], Vec::new()),
        };
        Ok(Self {
            source,
            spec: AudioSpec {
                sample_rate: layout.sample_rate,
                channels: layout.channels,
                format,
            },
            total: layout.total_frames(),
            layout,
            position: 0,
            bytes: vec![0; BLOCK_FRAMES * layout.frame_len() as usize],
            int_planes,
            float_planes,
        })
    }

    fn convert(&mut self, frames: usize) {
        let frame_len = self.layout.frame_len() as usize;
        convert_pcm(
            self.layout.encoding,
            &self.bytes[..frames * frame_len],
            frames,
            &mut self.int_planes,
            &mut self.float_planes,
        );
    }
}

/// Convertit `frames` trames entrelacées de `data` dans les plans entiers ou flottants.
/// Partagé par le décodeur de fichiers PCM et le décodeur de paquets PCM (Matroska).
pub(crate) fn convert_pcm(
    encoding: PcmEncoding,
    data: &[u8],
    frames: usize,
    int_planes: &mut [Vec<i32>],
    float_planes: &mut [Vec<f32>],
) {
    match encoding {
        PcmEncoding::Int {
            bytes,
            little_endian,
            unsigned,
        } => {
            let planes = int_planes;
            // Largeur connue à la compilation : lecture d'octets sans boucle interne.
            match (bytes, little_endian) {
                (1, _) => deinterleave::<1, _>(data, planes, frames, |raw| {
                    let value = i32::from(raw[0] as i8);
                    if unsigned { value ^ -128 } else { value }
                }),
                (2, true) => deinterleave::<2, _>(data, planes, frames, |raw| {
                    i32::from(i16::from_le_bytes(raw))
                }),
                (2, false) => deinterleave::<2, _>(data, planes, frames, |raw| {
                    i32::from(i16::from_be_bytes(raw))
                }),
                (3, true) => deinterleave::<3, _>(data, planes, frames, |raw| {
                    i32::from_le_bytes([0, raw[0], raw[1], raw[2]]) >> 8
                }),
                (3, false) => deinterleave::<3, _>(data, planes, frames, |raw| {
                    i32::from_be_bytes([raw[0], raw[1], raw[2], 0]) >> 8
                }),
                (_, true) => deinterleave::<4, _>(data, planes, frames, i32::from_le_bytes),
                (_, false) => deinterleave::<4, _>(data, planes, frames, i32::from_be_bytes),
            }
        }
        PcmEncoding::Alaw => {
            deinterleave::<1, _>(data, int_planes, frames, |raw| i32::from(alaw_to_linear(raw[0])))
        }
        PcmEncoding::Mulaw => {
            deinterleave::<1, _>(data, int_planes, frames, |raw| i32::from(mulaw_to_linear(raw[0])))
        }
        PcmEncoding::Float {
            bytes,
            little_endian,
        } => {
            let planes = float_planes;
            match (bytes, little_endian) {
                (4, true) => deinterleave::<4, _>(data, planes, frames, f32::from_le_bytes),
                (4, false) => deinterleave::<4, _>(data, planes, frames, f32::from_be_bytes),
                (_, true) => deinterleave::<8, _>(data, planes, frames, |raw| {
                    f64::from_le_bytes(raw) as f32
                }),
                (_, false) => deinterleave::<8, _>(data, planes, frames, |raw| {
                    f64::from_be_bytes(raw) as f32
                }),
            }
        }
    }
}

/// G.711 loi A → linéaire 16 bits (ITU-T G.711 : signe, segment sur 3 bits, mantisse sur 4).
/// Les bits pairs sont inversés à la transmission (masque 0x55).
fn alaw_to_linear(value: u8) -> i16 {
    let value = value ^ 0x55;
    let mantissa = i16::from(value & 0x0F) << 4;
    let segment = (value & 0x70) >> 4;
    let magnitude = match segment {
        0 => mantissa + 8,
        _ => (mantissa + 0x108) << (segment - 1),
    };
    if value & 0x80 != 0 { magnitude } else { -magnitude }
}

/// G.711 loi µ → linéaire 16 bits (octet complémenté, biais de 0x84).
fn mulaw_to_linear(value: u8) -> i16 {
    let value = !value;
    let magnitude = ((i16::from(value & 0x0F) << 3) + 0x84) << ((value & 0x70) >> 4);
    if value & 0x80 != 0 { 0x84 - magnitude } else { magnitude - 0x84 }
}

/// Répartit des trames entrelacées dans les plans, un échantillon de `W` octets à la fois.
#[inline(always)]
fn deinterleave<const W: usize, T: Copy>(
    data: &[u8],
    planes: &mut [Vec<T>],
    frames: usize,
    decode: impl Fn([u8; W]) -> T,
) {
    let channels = planes.len();
    match channels {
        // Stéréo : cas dominant, deux plans écrits dans la même boucle.
        2 => {
            let (left, right) = planes.split_at_mut(1);
            let (left, right) = (&mut left[0][..frames], &mut right[0][..frames]);
            for ((frame, left), right) in data.chunks_exact(2 * W).zip(left).zip(right) {
                *left = decode(frame[..W].try_into().unwrap());
                *right = decode(frame[W..].try_into().unwrap());
            }
        }
        _ => {
            for (channel, plane) in planes.iter_mut().enumerate() {
                let offset = channel * W;
                for (frame, sample) in data.chunks_exact(channels * W).zip(&mut plane[..frames]) {
                    *sample = decode(frame[offset..offset + W].try_into().unwrap());
                }
            }
        }
    }
}

impl AudioDecoder for PcmDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.total)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let frames = (self.total - self.position).min(BLOCK_FRAMES as u64) as usize;
        if frames == 0 {
            return Ok(None);
        }
        let length = frames * self.layout.frame_len() as usize;
        let mut filled = 0;
        while filled < length {
            match self.source.read(&mut self.bytes[filled..length]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        // Fichier raccourci depuis l'ouverture : rendre les trames complètes lues.
        let frames = filled / self.layout.frame_len() as usize;
        if frames == 0 {
            self.total = self.position;
            return Ok(None);
        }
        self.convert(frames);
        self.position += frames as u64;
        let planes = match self.spec.format {
            SampleFormat::Float => AudioPlanes::Float(&self.float_planes),
            _ => AudioPlanes::Int(&self.int_planes),
        };
        Ok(Some(AudioBlock {
            spec: self.spec,
            frames,
            planes,
        }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.total);
        self.source
            .seek(SeekFrom::Start(self.layout.data_offset + target * self.layout.frame_len()))?;
        self.position = target;
        Ok(target)
    }
}

#[cfg(test)]
#[path = "pcm_decoder_tests.rs"]
mod tests;
