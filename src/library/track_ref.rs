//! Désignation d'une piste : un chemin, la piste dans le fichier (image SACD) et sa plage
//! (feuille CUE).

use super::library_track::LibraryTrack;
use crate::decoder::{TrackId, TrackRange};
use std::path::PathBuf;

/// Piste à lire (file du lecteur, flux HTTP) : un fichier, une piste d'image SACD, ou une
/// plage du fichier (piste d'une feuille CUE). Se construit depuis un chemin (`"a.flac"`,
/// `PathBuf`, `&Path`), une fiche de bibliothèque (`&LibraryTrack`), `TrackRef::new(chemin,
/// TrackId)` ou `TrackRef::with_range(chemin, TrackRange)`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackRef {
    pub path: PathBuf,
    pub track: TrackId,
    /// Plage lue dans la piste (`None` : toute la piste).
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub range: Option<TrackRange>,
}

impl<P: Into<PathBuf>> From<P> for TrackRef {
    fn from(path: P) -> Self {
        Self { path: path.into(), track: TrackId::WHOLE, range: None }
    }
}

impl TrackRef {
    pub fn new(path: impl Into<PathBuf>, track: TrackId) -> Self {
        Self { path: path.into(), track, range: None }
    }

    /// Plage `range` du fichier `path` (piste d'une feuille CUE).
    pub fn with_range(path: impl Into<PathBuf>, range: TrackRange) -> Self {
        Self { path: path.into(), track: TrackId::WHOLE, range: Some(range) }
    }
}

impl From<&LibraryTrack> for TrackRef {
    fn from(track: &LibraryTrack) -> Self {
        Self { path: track.path.clone(), track: track.track, range: None }
    }
}
