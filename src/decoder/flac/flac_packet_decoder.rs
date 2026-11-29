//! FLAC transporté par paquets (MPEG-4 `fLaC`/`dfLa`) : un paquet = une trame FLAC.

use super::flac_frame_decoder::FlacFrameDecoder;
use crate::decoder::{AudioBlock, AudioSpec, PacketDecoder};
use crate::source::codec::flac::parse_flac_stream_info;
use std::io;

pub(crate) struct FlacPacketDecoder {
    frame: FlacFrameDecoder,
}

impl FlacPacketDecoder {
    /// `stream_info` : les 34 octets de STREAMINFO.
    pub(crate) fn new(stream_info: &[u8]) -> io::Result<Self> {
        let info = parse_flac_stream_info(stream_info)?;
        Ok(Self {
            frame: FlacFrameDecoder::new(&info),
        })
    }
}

impl PacketDecoder for FlacPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let decoded = self.frame.decode(packet)?;
        Ok(self.frame.block(decoded.header.block_size as usize))
    }

    fn reset(&mut self) {}
}
