//! Bibliothèque : fiche d'une piste (colonnes d'un cache de bibliothèque) et scan parallèle
//! d'un dossier, annulable, qui saute les fichiers inchangés.
mod library_scanner;
mod library_track;
mod track_ref;
pub use library_scanner::{FileStamp, LibraryScanner, ScanCancel, ScanEvent, ScanProgress, ScanSummary, is_audio_file};
pub use library_track::{LibraryTrack, SacdAreas, VALUE_SEPARATOR, scan_file};
pub use track_ref::TrackRef;

#[cfg(test)]
#[path = "library_scanner_tests.rs"]
mod tests;
