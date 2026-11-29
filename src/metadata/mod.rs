//! Métadonnées : tags et propriétés audio d'un fichier ou d'une piste, en une lecture.
mod audio_metadata;
pub use audio_metadata::{AudioMetadata, AudioProperties, read_metadata, read_metadata_from, read_track_metadata, read_track_metadata_from};
