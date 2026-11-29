//! Décodeur MPEG Audio : couches I, II et III (MP1, MP2, MP3), MPEG-1, MPEG-2 et MPEG-2.5.
mod mpeg_audio_dct32;
mod mpeg_audio_decoder;
mod mpeg_audio_frame_decoder;
mod mpeg_audio_header;
mod mpeg_audio_huffman;
mod mpeg_audio_huffman_tables;
mod mpeg_audio_hybrid;
mod mpeg_audio_layer1;
mod mpeg_audio_layer2;
mod mpeg_audio_layer2_tables;
mod mpeg_audio_layer3;
mod mpeg_audio_layer3_stereo;
mod mpeg_audio_layer3_tables;
mod mpeg_audio_synthesis;
mod mpeg_audio_synthesis_window;
pub use mpeg_audio_decoder::MpegAudioDecoder;
pub(crate) use mpeg_audio_frame_decoder::MpegFrameDecoder;
pub(crate) use mpeg_audio_header::{
    ChannelMode, FrameHeader, HEADER_LEN, MpegVersion, has_valid_fields, is_sync_word,
};
