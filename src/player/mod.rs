//! Lecteur local : un thread de décodage remplit un tampon sans verrou de plusieurs
//! secondes, un thread de sortie le vide vers la carte son.
mod audio_player;
mod decode_thread;
mod equalizer_stage;
mod loop_decoder;
mod loop_range;
mod network_file;
mod output_thread;
mod play_queue;
mod player_events;
mod player_options;
mod quality_profile;
mod sample_chunk;
mod spsc_queue;
mod stream_head;
mod track_source;

pub use audio_player::{AudioPlayer, PlaybackChain, PlaybackState, PlayerEvent, PlayerStatus};
pub use loop_range::LoopRange;
pub use output_thread::{OutputOpener, system_opener};
pub use play_queue::{QueueItem, QueueItemId, QueueSnapshot, RepeatMode};
pub use player_events::{EventSubscription, NextEvent};
pub use player_options::{CrossfadeSettings, DsdOutput, KeepOutput, MultichannelDsd, PlayerOptions, ReplayGainMode, ReplayGainSettings};
pub use quality_profile::QualityProfile;
pub use track_source::SourceProvider;
