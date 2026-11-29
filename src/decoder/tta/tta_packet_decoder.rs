//! Trames TTA d'un conteneur (Matroska `A_TTA1`) : la piste donne canaux, profondeur et
//! fréquence, la durée du segment donne le nombre d'échantillons (comme FFmpeg). Une trame
//! dure `256 · fréquence / 245` échantillons ; la dernière, plus courte, est reconnue quand
//! il ne reste que son CRC. Trame illisible : rendue muette, pour préserver la durée.

use super::tta_frame_decoder::TtaFrameDecoder;
use crate::decoder::{AudioBlock, AudioSpec, PacketDecoder};
use crate::source::format::tta::TtaStream;
use std::io;

pub(crate) struct TtaPacketDecoder {
    frame: TtaFrameDecoder,
    frame_length: usize,
    last_frame_length: usize,
}

impl TtaPacketDecoder {
    pub(crate) fn new(stream: TtaStream) -> io::Result<Self> {
        stream.validate()?;
        Ok(Self {
            frame: TtaFrameDecoder::new(&stream),
            frame_length: stream.frame_length() as usize,
            last_frame_length: stream.last_frame_length() as usize,
        })
    }
}

/// Échantillons du flux d'après la durée Matroska (en unités de `scale` nanosecondes),
/// arrondis à l'échantillon le plus proche.
pub(crate) fn samples_from_duration(duration: f64, scale: u64, sample_rate: u32) -> u64 {
    let nanoseconds = (duration * scale as f64) as i128;
    ((nanoseconds * i128::from(sample_rate) + 500_000_000) / 1_000_000_000).max(0) as u64
}

impl PacketDecoder for TtaPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        if self.frame.decode(packet, self.frame_length, Some(self.last_frame_length)).is_err() {
            self.frame.silence(self.frame_length);
        }
        Ok(AudioBlock { spec: self.frame.spec(), frames: self.frame.frames(), planes: self.frame.planes() })
    }

    /// Chaque trame repart d'un état neuf : rien à oublier.
    fn reset(&mut self) {}
}
