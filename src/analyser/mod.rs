//! Coordination de la détection, parcours des dossiers et diagnostics.
pub(crate) mod audio_analyser;
mod diagnostics;
// Analyse parallèle : utilisée par les tests et les bancs, pas encore branchée sur le scan.
#[cfg(any(test, feature = "compare-symphonia"))]
mod parallel_audio_scan;
pub use audio_analyser::{AudioAnalysis, analyse_audio_directory, analyse_audio_file, read_audio_file};
pub(crate) use audio_analyser::read_audio_analysis_from;
#[cfg(all(test, feature = "compare-symphonia"))]
pub(crate) use audio_analyser::read_audio_format_from;
pub use diagnostics::inspect_audio_file;

#[cfg(test)]
#[path = "tests/additional_format_tests.rs"]
mod additional_format_tests;
#[cfg(test)]
#[path = "tests/public_corpus_tests.rs"]
mod public_corpus_tests;

#[cfg(feature = "compare-symphonia")]
mod comparison;
#[cfg(all(test, feature = "compare-symphonia"))]
pub(crate) use comparison::compare_dsd_with_ffmpeg;
// Les outils de comparaison importent encore le parcours depuis l'analyseur.
#[cfg(feature = "compare-symphonia")]
pub(crate) use crate::util::collect_audio::collect_audio_files_with_progress;
// Bancs de développement utilisés par la CLI : publics mais hors documentation.
#[cfg(feature = "compare-symphonia")]
#[doc(hidden)]
pub use comparison::{
    AacComparisonOptions, DecodeComparisonOptions, FfmpegComparisonOptions, compare_with_ffmpeg, compare_aac_decoding, compare_audio_decoding, compare_audio_detection, compare_io_optimizations, compare_optimizations,
    compare_parallel_detection, TagComparisonOptions, compare_tags_with_ffprobe, TagWritingOptions, compare_tag_writing,
};
