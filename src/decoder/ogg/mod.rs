//! Décodage des fichiers Ogg : datation des paquets, rognage et déplacement, codecs Vorbis et FLAC.
mod ogg_decoder;
mod ogg_packet_codec;
pub(crate) use ogg_decoder::{open_ogg_decoder, open_ogg_stream_decoder};
