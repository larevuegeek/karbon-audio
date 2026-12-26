//! L'essentiel en un import : `use karbon_audio::prelude::*;`
//!
//! Lecture des fichiers (décodage, tags, métadonnées), bibliothèque (scan, fiches), égaliseur,
//! streaming HTTP et transcodage (`transcode`), lecteur local (`player`), sortie AirPlay (`airplay`).

pub use crate::decoder::{AudioDecoder, AudioSpec, DecoderOptions, SampleFormat, TrackId, TrackRange, list_audio_tracks, open_audio_decoder, open_audio_range, open_audio_track};
pub use crate::dsp::{EqBand, EqFilter, EqPreset, Equalizer, EqualizerSettings, parse_equalizer_apo, to_equalizer_apo};
pub use crate::library::{LibraryScanner, LibraryTrack, ScanCancel, ScanEvent, ScanProgress, ScanSummary, TrackRef, scan_file};
pub use crate::metadata::{AudioMetadata, AudioProperties, read_metadata, read_track_metadata};
pub use crate::source::codec::AudioCodec;
pub use crate::source::format::AudioFileFormat;
pub use crate::tags::{Chapter, Picture, PictureKind, TagKey, Tags, WriteOptions, load_picture, read_chapters, read_tags, write_tags};

#[cfg(feature = "transcode")]
pub use crate::resampler::ResamplerQuality;
#[cfg(feature = "transcode")]
pub use crate::streaming::{AudioStream, StreamFormat, StreamOptions, open_stream};
#[cfg(feature = "transcode")]
pub use crate::transcoder::{TranscodeContainer, TranscodeOptions, Transcoder, transcode_file};

#[cfg(feature = "output")]
pub use crate::output::{
    DeviceBus, DeviceCapabilities, HardwareFormat, OutputDevice, OutputDeviceDetails, OutputFallback, OutputOptions, device_capabilities,
    list_output_details, list_output_devices,
};

#[cfg(feature = "player")]
pub use crate::player::{
    AudioPlayer, CrossfadeSettings, DsdOutput, EventSubscription, KeepOutput, LoopRange, MultichannelDsd, PlaybackChain, PlaybackState, PlayerEvent, PlayerOptions, PlayerStatus, QueueItem, QueueItemId, QueueSnapshot, ReplayGainMode,
    ReplayGainSettings, RepeatMode, SourceProvider, OutputOpener, system_opener, QualityProfile,
};
#[cfg(feature = "player")]
pub use crate::decoder::{InputFormat, StreamInput, StreamKind};

#[cfg(feature = "airplay")]
pub use crate::output::airplay::{AirplayDevice, AirplayDisplay, AirplayEncryption, AirplayFailure, AirplayTarget, NowPlaying, discover_airplay_devices, discover_airplay_devices_on};
