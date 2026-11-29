//! Décodeur Opus (RFC 6716 avec les correctifs de la RFC 8251) : SILK, CELT et hybride,
//! flux multiples (RFC 7845), sortie flottante à 48 kHz.
mod opus_celt_bands;
mod opus_celt_decoder;
mod opus_celt_energy;
mod opus_celt_fft;
mod opus_celt_lpc;
mod opus_celt_mdct;
mod opus_celt_pvq;
mod opus_celt_rate;
mod opus_celt_tables;
mod opus_decoder;
mod opus_frame_decoder;
mod opus_header;
mod opus_packet;
mod opus_range_decoder;
mod opus_silk_cng;
mod opus_silk_decoder;
mod opus_silk_frame;
mod opus_silk_indices;
mod opus_silk_math;
mod opus_silk_nlsf;
mod opus_silk_plc;
mod opus_silk_resampler;
mod opus_silk_stereo;
mod opus_silk_tables;
pub(crate) use opus_decoder::OpusDecoder;
pub(crate) use opus_header::OpusHeader;
pub(crate) use opus_packet::packet_duration as opus_packet_duration;
