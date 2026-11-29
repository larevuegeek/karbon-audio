//! Décodeur PCM non compressé (WAVE, AIFF/AIFC, Wave64, AU, CAF) et paquets PCM (Matroska).
mod pcm_decoder;
mod pcm_packet_decoder;
pub use pcm_decoder::PcmDecoder;
pub(crate) use pcm_packet_decoder::PcmPacketDecoder;
