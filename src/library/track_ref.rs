//! Désignation d'une piste : un chemin, et la piste dans le fichier (image SACD).

use super::library_track::LibraryTrack;
use crate::decoder::TrackId;
use std::path::PathBuf;

/// Piste à lire (file du lecteur, flux HTTP) : un fichier, ou une piste d'image SACD.
/// Se construit depuis un chemin (`"a.flac"`, `PathBuf`, `&Path`), une fiche de
/// bibliothèque (`&LibraryTrack`) ou `TrackRef::new(chemin, TrackId)`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackRef {
    pub path: PathBuf,
    pub track: TrackId,
}

impl<P: Into<PathBuf>> From<P> for TrackRef {
    fn from(path: P) -> Self {
        Self { path: path.into(), track: TrackId::WHOLE }
    }
}

impl TrackRef {
    pub fn new(path: impl Into<PathBuf>, track: TrackId) -> Self {
        Self { path: path.into(), track }
    }
}

impl From<&LibraryTrack> for TrackRef {
    fn from(track: &LibraryTrack) -> Self {
        Self { path: track.path.clone(), track: track.track }
    }
}
