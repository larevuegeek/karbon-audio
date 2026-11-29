//! PCM transporté en paquets (Matroska `A_PCM/…`) : chaque paquet contient des trames
//! entières, converties comme celles d'un fichier PCM.

use super::pcm_decoder::convert_pcm;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data};
use crate::source::codec::pcm::PcmEncoding;
use std::io;

pub(crate) struct PcmPacketDecoder {
    encoding: PcmEncoding,
    spec: AudioSpec,
    int_planes: Vec<Vec<i32>>,
    float_planes: Vec<Vec<f32>>,
}

impl PcmPacketDecoder {
    pub(crate) fn new(encoding: PcmEncoding, sample_rate: u32, channels: u16) -> io::Result<Self> {
        if sample_rate == 0 || channels == 0 {
            return Err(invalid_data("Paramètres PCM invalides"));
        }
        let format = match encoding {
            PcmEncoding::Int { bytes, .. } => SampleFormat::Int { bits: bytes * 8 },
            PcmEncoding::Float { .. } => SampleFormat::Float,
            PcmEncoding::Alaw | PcmEncoding::Mulaw => SampleFormat::Int { bits: 16 },
        };
        let channels_len = usize::from(channels);
        let (int_planes, float_planes) = match format {
            SampleFormat::Float => (Vec::new(), vec![Vec::new(); channels_len]),
            _ => (vec![Vec::new(); channels_len], Vec::new()),
        };
        Ok(Self { encoding, spec: AudioSpec { sample_rate, channels, format }, int_planes, float_planes })
    }
}

impl PacketDecoder for PcmPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frame_len = usize::from(self.spec.channels) * usize::from(self.encoding.bytes());
        let frames = packet.len() / frame_len;
        for plane in &mut self.int_planes {
            plane.resize(frames, 0);
        }
        for plane in &mut self.float_planes {
            plane.resize(frames, 0.0);
        }
        convert_pcm(self.encoding, &packet[..frames * frame_len], frames, &mut self.int_planes, &mut self.float_planes);
        let planes = match self.spec.format {
            SampleFormat::Float => AudioPlanes::Float(&self.float_planes),
            _ => AudioPlanes::Int(&self.int_planes),
        };
        Ok(AudioBlock { spec: self.spec, frames, planes })
    }

    fn reset(&mut self) {}
}
