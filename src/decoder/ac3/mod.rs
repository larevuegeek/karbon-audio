//! Décodeur Dolby Digital AC-3 (ATSC A/52) et E-AC-3 (annexe E) : en-têtes, allocation de
//! bits, mantisses, couplage, extension spectrale, AHT, transformée inverse, sous-flux
//! dépendants ; lecture du flux brut, du WAVE (0x2000, SPDIF) et des paquets MPEG-4.
mod ac3_bit_allocation;
mod ac3_bit_reader;
mod ac3_crc;
mod ac3_decoder;
mod ac3_dither;
mod ac3_frame_decoder;
mod ac3_header;
mod ac3_imdct;
mod ac3_layout;
mod ac3_mantissas;
mod ac3_packet_decoder;
mod ac3_stream_reader;
mod ac3_substream;
mod ac3_tables;
mod ac3_wave;
mod eac3_aht;
mod eac3_spx;
mod eac3_vq_tables;
pub use ac3_decoder::Ac3Decoder;
#[cfg(feature = "compare-symphonia")]
pub(crate) use ac3_frame_decoder::set_ffmpeg_compatibility;
pub(crate) use ac3_packet_decoder::{Ac3PacketDecoder, config_from_frame as ac3_config_from_frame};
