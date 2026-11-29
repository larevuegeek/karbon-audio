//! Décodage d'une trame MPEG Audio complète vers des tampons planaires `f32`, quel que soit
//! le conteneur (flux brut, MP4, Matroska…). Le layer, la fréquence et le nombre de canaux
//! sont fixés par la première trame : une trame d'un autre layer ou d'une autre fréquence est
//! refusée ; une trame mono dans un flux stéréo est dupliquée, une trame stéréo dans un flux
//! mono est réduite à la moyenne des deux canaux (changements de mode des radios).

use super::mpeg_audio_header::FrameHeader;
use super::mpeg_audio_layer1::decode_layer1;
use super::mpeg_audio_layer2::decode_layer2;
use super::mpeg_audio_layer3::Layer3;
use super::mpeg_audio_synthesis::SynthesisFilter;
use crate::decoder::{
    AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data,
};
use std::io;

pub(crate) struct MpegFrameDecoder {
    layer: u8,
    spec: AudioSpec,
    synthesis: Box<[SynthesisFilter; 2]>,
    layer3: Option<Box<Layer3>>,
    /// Échantillons de sous-bandes des couches I et II.
    subbands: Box<[[f32; 1152]; 2]>,
    planes: Vec<Vec<f32>>,
}

impl MpegFrameDecoder {
    pub(crate) fn new(header: &FrameHeader) -> Self {
        let channels = header.channels();
        Self {
            layer: header.layer,
            spec: AudioSpec {
                sample_rate: header.sample_rate,
                channels: channels as u16,
                format: SampleFormat::Float,
            },
            synthesis: Box::new([SynthesisFilter::new(), SynthesisFilter::new()]),
            layer3: (header.layer == 3).then(|| Box::new(Layer3::new())),
            subbands: Box::new([[0.0; 1152]; 2]),
            // Toujours deux plans : une trame stéréo peut survenir dans un flux mono.
            planes: (0..2).map(|_| vec![0.0; 1152]).collect(),
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Oublie l'état hérité des trames précédentes (réservoir, recouvrement, filtres).
    pub(crate) fn reset(&mut self) {
        for filter in self.synthesis.iter_mut() {
            filter.reset();
        }
        if let Some(layer3) = &mut self.layer3 {
            layer3.reset();
        }
    }

    /// Décode la trame `frame` (en-tête compris) ; renvoie le nombre d'échantillons par canal.
    pub(crate) fn decode_frame(
        &mut self,
        frame: &[u8],
        header: &FrameHeader,
    ) -> io::Result<usize> {
        if header.layer != self.layer {
            return Err(invalid_data("Layer MPEG différent du flux"));
        }
        if header.sample_rate != self.spec.sample_rate {
            return Err(invalid_data("Fréquence MPEG différente du flux"));
        }
        if frame.len() < header.frame_len {
            return Err(invalid_data("Trame MPEG incomplète"));
        }
        let frame = &frame[..header.frame_len];
        match header.layer {
            1 => decode_layer1(
                frame,
                header,
                &mut self.synthesis,
                &mut self.planes,
                &mut self.subbands,
            )?,
            2 => decode_layer2(
                frame,
                header,
                &mut self.synthesis,
                &mut self.planes,
                &mut self.subbands,
            )?,
            _ => match &mut self.layer3 {
                Some(layer3) => {
                    layer3.decode(frame, header, &mut self.synthesis, &mut self.planes)?
                }
                None => return Err(invalid_data("Layer MPEG différent du flux")),
            },
        }
        let frames = header.samples();
        let [first, second] = &mut self.planes[..] else {
            return Err(invalid_data("Plans MPEG absents"));
        };
        match (header.channels(), self.spec.channels) {
            (1, 2) => second[..frames].copy_from_slice(&first[..frames]),
            (2, 1) => {
                for (left, right) in first[..frames].iter_mut().zip(&second[..frames]) {
                    *left = (*left + *right) * 0.5;
                }
            }
            _ => {}
        }
        Ok(frames)
    }

    /// Bloc des échantillons `start..start + count` de la dernière trame décodée.
    pub(crate) fn block(&mut self, start: usize, count: usize) -> AudioBlock<'_> {
        if start > 0 {
            for plane in &mut self.planes {
                plane.copy_within(start..start + count, 0);
            }
        }
        AudioBlock {
            spec: self.spec,
            frames: count,
            planes: AudioPlanes::Float(&self.planes[..usize::from(self.spec.channels)]),
        }
    }
}

impl PacketDecoder for MpegFrameDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let word = packet
            .get(..4)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .ok_or_else(|| invalid_data("Paquet MPEG trop court"))?;
        let header =
            FrameHeader::parse(word).ok_or_else(|| invalid_data("En-tête MPEG invalide"))?;
        let frames = self.decode_frame(packet, &header)?;
        Ok(self.block(0, frames))
    }

    fn reset(&mut self) {
        MpegFrameDecoder::reset(self);
    }
}
