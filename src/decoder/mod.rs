//! Décodage des échantillons : contrat commun, outils partagés et décodeurs par codec.
pub(crate) mod aac;
pub(crate) mod ac3;
pub(crate) mod amr;
pub(crate) mod ape;
mod adpcm;
mod audio_decoder;
mod audio_decoder_factory;
mod audio_track;
mod range_decoder;
mod track_range;
pub(crate) mod alac;
pub(crate) mod bit_reader;
pub(crate) mod dsd;
pub(crate) mod dst;
#[cfg(feature = "dts")]
pub(crate) mod dts;
pub(crate) mod flac;
pub(crate) mod lsb_bit_reader;
pub(crate) mod matroska;
pub(crate) mod md5;
pub(crate) mod mpeg4;
pub(crate) mod mpeg_audio;
pub(crate) mod musepack;
mod ogg;
pub(crate) mod opus;
pub(crate) mod pcm;
pub(crate) mod sacd;
pub(crate) mod speex;
pub(crate) mod stream_input;
pub(crate) mod truehd;
pub(crate) mod tta;
pub(crate) mod vorbis;
pub(crate) mod wavpack;
#[cfg(feature = "wma")]
pub(crate) mod wma;
pub use audio_decoder::*;
pub use audio_decoder_factory::{open_audio_decoder, open_audio_decoder_from};
#[cfg(feature = "player")]
pub(crate) use audio_decoder_factory::open_analysed_decoder;
pub use stream_input::{InputFormat, StreamInput, StreamKind, open_stream_decoder};
pub use range_decoder::{RangeDecoder, open_audio_range};
pub use track_range::TrackRange;
pub use audio_track::{AudioTrack, TrackArea, TrackId, list_audio_tracks, list_audio_tracks_from, open_audio_track, open_audio_track_from};
