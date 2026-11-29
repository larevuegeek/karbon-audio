//! Streaming HTTP : une piste servie telle quelle quand le client sait la lire, transcodée
//! en FLAC ou WAVE sinon, comme un `Read + Send` avec son type MIME.
mod audio_stream;
pub use audio_stream::{AudioStream, StreamFormat, StreamOptions, browser_playable, open_stream};

#[cfg(test)]
#[path = "audio_stream_tests.rs"]
mod tests;
