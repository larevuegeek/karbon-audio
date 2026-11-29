//! Décodeur AAC (ISO/IEC 13818-7, 14496-3) : configuration, Huffman, flux de canal, TNS,
//! banc de filtres et décodeur de paquets.
mod aac_config;
mod aac_decoder;
mod aac_fft;
mod aac_filterbank;
mod aac_huffman;
mod aac_huffman_tables;
mod aac_ics;
pub(crate) mod aac_imdct;
mod aac_ps;
mod aac_ps_data;
mod aac_ps_tables;
mod aac_qmf;
mod aac_sbr;
mod aac_sbr_data;
mod aac_sbr_freq;
mod aac_sbr_hf;
mod aac_sbr_tables;
mod aac_tables;
mod aac_tns;
mod raw_aac_decoder;
pub use aac_config::{AudioSpecificConfig, ProgramConfig};
pub use aac_decoder::AacDecoder;
pub(crate) use aac_imdct::{DctBuffers, Imdct};
pub use raw_aac_decoder::RawAacDecoder;

#[cfg(test)]
#[path = "aac_decoder_tests.rs"]
mod tests;
