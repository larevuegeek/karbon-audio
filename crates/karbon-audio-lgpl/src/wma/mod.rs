//! Décodeurs WMA (Windows Media Audio) : v1, v2, Pro, Lossless et Voice, paquet par paquet.
//! Le lecteur de conteneur (ASF) est dans karbon-audio, qui découpe les objets média en
//! paquets de `block_align` octets.
mod wma_lossless_decoder;
mod wma_packet_decoder;
mod wma_pro_decoder;
mod wma_pro_tables;
mod wma_stream;
mod wma_tables;
mod wma_v2_decoder;
mod wma_vlc;
mod wma_voice_decoder;
mod wma_voice_tables;
mod wma_voice_transforms;
pub use wma_packet_decoder::{WmaPacketDecoder, WmaVariant, make_wma_decoder};
pub use wma_stream::WmaStream;
