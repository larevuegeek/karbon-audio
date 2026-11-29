//! Décodeur FLAC (RFC 9639) : trames, sous-trames et lecture du format natif.
mod flac_crc;
mod flac_decoder;
mod flac_frame;
mod flac_frame_decoder;
mod flac_packet_decoder;
mod flac_subframe;
pub use flac_decoder::FlacDecoder;
#[cfg(feature = "transcode")]
pub(crate) use flac_crc::{crc8, crc16};
pub(crate) use flac_frame::{FrameHeader, has_frame_sync, parse_frame_header};
pub(crate) use flac_frame_decoder::FlacFrameDecoder;
pub(crate) use flac_packet_decoder::FlacPacketDecoder;

#[cfg(test)]
#[path = "flac_decoder_tests.rs"]
mod tests;
