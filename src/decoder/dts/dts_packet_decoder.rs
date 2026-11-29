//! Paquets DTS d'un conteneur (Matroska `A_DTS`) : un paquet = une trame Core et son
//! sous-flux d'extension (XLL, XBR, X96, LBR…), décodés comme ceux d'un flux brut.

use super::dts_frame::{DtsFormat, FrameDecoder};
use crate::decoder::{AudioBlock, AudioSpec, PacketDecoder, SampleFormat, unsupported};
use std::io;

pub(crate) struct DtsPacketDecoder {
    frame: FrameDecoder,
    spec: AudioSpec,
}

impl DtsPacketDecoder {
    /// La disposition de sortie est celle du premier paquet décodable (du premier paquet XLL
    /// d'un flux qui en annonce) ; le décodeur repart ensuite du début.
    pub(crate) fn new<'a>(packets: impl IntoIterator<Item = &'a [u8]>) -> io::Result<Self> {
        let mut frame = FrameDecoder::new();
        for packet in packets {
            let _ = frame.decode(packet);
            if let Some(layout) = frame.layout() {
                frame.restart();
                let spec = AudioSpec {
                    sample_rate: layout.sample_rate,
                    channels: layout.channels() as u16,
                    format: match layout.format {
                        DtsFormat::Float => SampleFormat::Float,
                        DtsFormat::Int(bits) => SampleFormat::Int { bits },
                    },
                };
                return Ok(Self { frame, spec });
            }
        }
        Err(unsupported("Aucune trame DTS décodable"))
    }
}

impl PacketDecoder for DtsPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frames = self.frame.decode(packet)?;
        Ok(AudioBlock { spec: self.spec, frames, planes: self.frame.planes() })
    }

    fn reset(&mut self) {
        self.frame.reset();
    }

    fn restart(&mut self) {
        self.frame.restart();
    }
}
