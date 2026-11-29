//! Décodeur DST (Direct Stream Transfer, DSD compressé sans perte des SACD et DSDIFF,
//! ISO/IEC 14496-3 sous-partie 10) : en-tête de trame, tables, prédiction, décodage
//! arithmétique, puis lecture des trames d'un DSDIFF.
mod dst_arithmetic_decoder;
mod dst_decoder;
mod dst_frame;
mod dst_frame_decoder;
mod dst_prediction;
mod dst_tables;
#[cfg(test)]
pub(crate) mod dst_test_encoder;
pub use dst_decoder::DstDecoder;
pub(crate) use dst_frame_decoder::DstFrameDecoder;
