//! DTS Coherent Acoustics et DTS-HD (ETSI TS 102 114) : Core, extensions XCh, XXCh, X96, XBR,
//! sans perte XLL (Master Audio) et bas débit LBR (DTS Express), flux 16 ou 14 bits.
//! Les tables absentes de la norme viennent du crate `karbon-audio-lgpl` (feature `dts`).
mod dts_core;
mod dts_crc;
mod dts_decoder;
mod dts_exss;
mod dts_frame;
mod dts_packet_decoder;
mod dts_header;
mod dts_huffman;
mod dts_huffman_tables;
mod dts_lbr;
mod dts_lbr_bits;
mod dts_lbr_imdct;
mod dts_lbr_lfe;
mod dts_lbr_residual;
mod dts_lbr_synth;
#[cfg(test)]
mod dts_lbr_test_streams;
mod dts_lbr_tonal;
mod dts_qmf;
mod dts_qmf64;
mod dts_qmf64_tables;
mod dts_qmf_fixed;
mod dts_qmf_tables;
mod dts_speakers;
mod dts_stream;
mod dts_tables;
#[cfg(test)]
mod dts_test_streams;
mod dts_x96;
mod dts_xbr;
mod dts_xll;
mod dts_xll_chset;
mod dts_xll_filter;
mod dts_xll_tables;
mod dts_xxch;
use karbon_audio_lgpl::dts::{
    lbr_tables as dts_lbr_tables, qmf_fixed_tables as dts_qmf_fixed_tables,
    vq_tables as dts_vq_tables,
};
pub use dts_decoder::DtsDecoder;
pub(crate) use dts_packet_decoder::DtsPacketDecoder;
