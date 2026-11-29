//! Outils temporaires de mesure et références historiques, activés par compare-symphonia.
mod aac_comparison;
mod decoder_comparison;
mod dsd_ffmpeg_comparison;
mod ffmpeg_comparison;
mod optimization_baseline;
mod optimization_comparison;
mod optimization_io_baseline;
mod parallel_comparison;
pub(super) mod symphonia_comparison;
mod tags_comparison;
mod tags_writing_comparison;
pub use aac_comparison::{AacComparisonOptions, compare_aac_decoding};
pub use ffmpeg_comparison::{FfmpegComparisonOptions, compare_with_ffmpeg};
#[cfg(test)]
pub(crate) use dsd_ffmpeg_comparison::compare_dsd_with_ffmpeg;
pub use decoder_comparison::{DecodeComparisonOptions, compare_audio_decoding};
pub use optimization_comparison::{compare_io_optimizations, compare_optimizations};
pub use parallel_comparison::compare_parallel_detection;
pub use symphonia_comparison::compare_audio_detection;
pub use tags_comparison::{TagComparisonOptions, compare_tags_with_ffprobe};
pub use tags_writing_comparison::{TagWritingOptions, compare_tag_writing};
