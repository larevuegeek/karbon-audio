//! Décodage des paquets Speex : `frames_per_packet` trames par paquet (moins si le paquet se
//! termine avant), chacune arrondie en 16 bits comme `speex_decode_int`, puis étendue en
//! stéréo d'intensité pour un flux à deux canaux.

use super::speex_bits::SpeexBits;
use super::speex_narrowband::{FRAME, Frame, NarrowbandDecoder};
use super::speex_stereo::StereoState;
use super::speex_wideband::WidebandDecoder;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::source::codec::speex::SpeexHeader;
use std::io;

enum Layer {
    Narrow(Box<NarrowbandDecoder>),
    Wide(Box<WidebandDecoder>),
}

impl Layer {
    fn new(mode: u32) -> Self {
        match mode {
            0 => Self::Narrow(Box::new(NarrowbandDecoder::new(false))),
            1 => Self::Wide(Box::new(WidebandDecoder::wideband())),
            _ => Self::Wide(Box::new(WidebandDecoder::ultra_wideband())),
        }
    }

    fn narrowband(&mut self) -> &mut NarrowbandDecoder {
        match self {
            Self::Narrow(decoder) => decoder,
            Self::Wide(decoder) => decoder.narrowband(),
        }
    }
}

pub(crate) struct SpeexDecoder {
    header: SpeexHeader,
    layer: Layer,
    spec: AudioSpec,
    /// Trame en virgule flottante ; conservée d'une trame à l'autre comme la pile de libspeex
    /// (une bande basse vide n'y écrit pas son innovation).
    frame: Vec<f32>,
    pcm: Vec<i16>,
    planes: Vec<Vec<i32>>,
    stereo: StereoState,
}

impl SpeexDecoder {
    pub(crate) fn new(header: &SpeexHeader) -> Self {
        let frame = header.frame_size();
        let channels = usize::from(header.channels);
        Self {
            header: *header,
            layer: Layer::new(header.mode),
            spec: AudioSpec { sample_rate: header.rate, channels: header.channels, format: SampleFormat::Int { bits: 16 } },
            frame: vec![0.0; 2 * frame.max(FRAME)],
            pcm: vec![0; 2 * frame],
            planes: vec![Vec::with_capacity(frame * header.frames_per_packet as usize); channels],
            stereo: StereoState::default(),
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Échantillons par canal d'un paquet complet.
    pub(crate) fn packet_duration(&self) -> u64 {
        u64::from(self.header.frames_per_packet) * self.header.frame_size() as u64
    }

    /// Délai du décodeur : une sous-trame de la bande étroite, doublée par bande ajoutée.
    pub(crate) fn lookahead(&self) -> u64 {
        40 << self.header.mode
    }

    /// État d'un décodeur neuf.
    pub(crate) fn reset(&mut self) {
        *self = Self::new(&self.header);
    }

    /// Décode un paquet ; renvoie le nombre d'échantillons par canal.
    pub(crate) fn decode(&mut self, packet: &[u8]) -> io::Result<usize> {
        let size = self.header.frame_size();
        let stereo = self.header.channels == 2;
        for plane in &mut self.planes {
            plane.clear();
        }
        let mut bits = SpeexBits::new(packet);
        for index in 0..self.header.frames_per_packet {
            self.layer.narrowband().stereo = None;
            let result = match &mut self.layer {
                Layer::Narrow(decoder) => {
                    let (out, innovation) = self.frame.split_at_mut(FRAME);
                    decoder.decode(&mut bits, out, innovation)
                }
                Layer::Wide(decoder) => decoder.decode(&mut bits, &mut self.frame, None),
            };
            match result {
                Ok(Frame::Decoded) => {}
                Ok(Frame::End) => break,
                Err(error) if index == 0 => return Err(error),
                Err(_) => break,
            }
            // Débordement : trame lue au-delà du paquet, écartée comme le fait speexdec.
            if bits.remaining() < 0 {
                break;
            }
            for (sample, &value) in self.pcm.iter_mut().zip(&self.frame[..size]) {
                *sample = if value > 32767.0 {
                    32767
                } else if value < -32768.0 {
                    -32768
                } else {
                    (0.5 + f64::from(value)).floor() as i16
                };
            }
            // Requête stéréo lue pendant la trame : appliquée avant son extension, comme le
            // rappel de libspeex (ignorée pour un flux mono).
            if let Some(request) = self.layer.narrowband().stereo.take()
                && stereo
            {
                self.stereo.apply(request);
            }
            if stereo {
                self.stereo.decode(&mut self.pcm, size);
                for pair in self.pcm[..2 * size].as_chunks::<2>().0 {
                    self.planes[0].push(i32::from(pair[0]));
                    self.planes[1].push(i32::from(pair[1]));
                }
            } else {
                self.planes[0].extend(self.pcm[..size].iter().map(|&sample| i32::from(sample)));
            }
        }
        Ok(self.planes[0].len())
    }

    pub(crate) fn block(&self, frames: usize) -> AudioBlock<'_> {
        AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Int(&self.planes) }
    }

    /// Retire `skip` échantillons en tête du dernier paquet décodé (`frames` échantillons).
    pub(crate) fn discard_front(&mut self, skip: usize, frames: usize) {
        for plane in &mut self.planes {
            plane.truncate(frames);
            plane.drain(..skip.min(plane.len()));
        }
    }
}
