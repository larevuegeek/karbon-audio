//! Transcodage : décodage, conversion DSD → PCM, rééchantillonnage, requantification et
//! encodage FLAC/WAVE (ou AAC avec perte), exposés comme un flux d'octets (`Read`) pour le streaming.
mod dsd_pcm_decoder;
mod dsd_to_pcm;
mod sample_quantizer;
mod transcode_file;
mod transcoder;
pub use dsd_pcm_decoder::DsdPcmDecoder;
pub use dsd_to_pcm::DsdToPcm;
pub use sample_quantizer::SampleQuantizer;
pub use transcode_file::transcode_file;
pub use transcoder::{DEFAULT_AAC_BITRATE, TranscodeContainer, TranscodeOptions, Transcoder};
