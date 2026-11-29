//! Scan parallèle d'une bibliothèque : parcours des dossiers, fichiers audio reconnus à leur
//! extension, un fichier par travailleur, fiches remises au fil de l'eau sur le thread de
//! l'appelant (insertion en base par lots, sans tout garder en mémoire).
//!
//! Un fichier inchangé depuis le dernier passage (taille et date de modification, jugées
//! par l'appelant) n'est pas ouvert. Le scan s'annule depuis n'importe quel thread.

use super::library_track::{LibraryTrack, SacdAreas, scan_file_with};
use crate::source::format::{AudioFileFormat, expect_audio_format};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Taille et date d'un fichier, pour décider s'il faut le relire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Arrêt d'un scan, à cloner vers un autre thread. Les fichiers en cours se terminent,
/// aucun autre n'est ouvert.
#[derive(Debug, Clone, Default)]
pub struct ScanCancel(Arc<AtomicBool>);

impl ScanCancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Avancement : fichiers traités sur fichiers trouvés.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanProgress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug)]
pub enum ScanEvent {
    /// Fiche d'une piste (plusieurs pour une image SACD, à la suite).
    Track(Box<LibraryTrack>),
    /// Fichier jugé inchangé, non relu.
    Unchanged(PathBuf),
    /// Fichier illisible, ou dossier inaccessible.
    Failed { path: PathBuf, error: io::Error },
}

/// Bilan d'un scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScanSummary {
    pub files: usize,
    pub tracks: usize,
    pub unchanged: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub elapsed: Duration,
}

type UnchangedFilter = Arc<dyn Fn(&FileStamp<'_>) -> bool + Send + Sync>;

/// Scanner de bibliothèque, configuré puis lancé par [`Self::scan`] :
///
/// ```no_run
/// use karbon_audio::library::{LibraryScanner, ScanEvent};
///
/// let summary = LibraryScanner::new().scan("/music", |event, progress| match event {
///     ScanEvent::Track(track) => println!("{}/{} {:?}", progress.done, progress.total, track.title),
///     ScanEvent::Failed { path, error } => eprintln!("{}: {error}", path.display()),
///     ScanEvent::Unchanged(_) => {}
/// });
/// println!("{} pistes", summary.tracks);
/// ```
#[derive(Clone)]
pub struct LibraryScanner {
    workers: usize,
    follow_links: bool,
    include_hidden: bool,
    sacd_areas: SacdAreas,
    unchanged: Option<UnchangedFilter>,
    cancel: ScanCancel,
}

impl Default for LibraryScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryScanner {
    /// Un travailleur par cœur (au plus 8), liens symboliques non suivis, fichiers cachés
    /// ignorés (`.xxx`, dont les `._xxx` de macOS), zone stéréo des SACD.
    pub fn new() -> Self {
        let workers = thread::available_parallelism().map_or(4, |count| count.get()).min(8);
        Self { workers, follow_links: false, include_hidden: false, sacd_areas: SacdAreas::default(), unchanged: None, cancel: ScanCancel::default() }
    }

    /// Nombre de fichiers lus en parallèle (1 : sur le thread de l'appelant).
    pub fn workers(mut self, workers: usize) -> Self {
        self.workers = workers.max(1);
        self
    }

    pub fn follow_links(mut self, follow: bool) -> Self {
        self.follow_links = follow;
        self
    }

    pub fn include_hidden(mut self, include: bool) -> Self {
        self.include_hidden = include;
        self
    }

    pub fn sacd_areas(mut self, areas: SacdAreas) -> Self {
        self.sacd_areas = areas;
        self
    }

    /// Fichiers à ne pas relire : `filter` reçoit taille et date, et répond `true` si la
    /// bibliothèque les connaît déjà ainsi. Appelé depuis les travailleurs.
    pub fn skip_unchanged(mut self, filter: impl Fn(&FileStamp<'_>) -> bool + Send + Sync + 'static) -> Self {
        self.unchanged = Some(Arc::new(filter));
        self
    }

    /// Commande d'arrêt du scan (à prendre avant de lancer `scan` depuis un autre thread).
    pub fn cancel_handle(&self) -> ScanCancel {
        self.cancel.clone()
    }

    /// Fichiers audio sous `root`, triés ; les dossiers illisibles sont renvoyés à part.
    pub fn collect_files(&self, root: impl AsRef<Path>) -> (Vec<PathBuf>, Vec<(PathBuf, io::Error)>) {
        let mut files = Vec::new();
        let mut errors = Vec::new();
        let mut pending = vec![root.as_ref().to_path_buf()];
        while let Some(directory) = pending.pop() {
            if self.cancel.is_cancelled() {
                break;
            }
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) => {
                    errors.push((directory, error));
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        errors.push((directory.clone(), error));
                        continue;
                    }
                };
                if !self.include_hidden && entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                let path = entry.path();
                let Ok(mut kind) = entry.file_type() else { continue };
                if kind.is_symlink() {
                    if !self.follow_links {
                        continue;
                    }
                    match fs::metadata(&path) {
                        Ok(metadata) => kind = metadata.file_type(),
                        Err(_) => continue,
                    }
                }
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file() && is_audio_file(&path) {
                    files.push(path);
                }
            }
        }
        files.sort();
        (files, errors)
    }

    /// Parcourt `root` puis lit ses fichiers audio ; `on_event` est appelé sur le thread
    /// de l'appelant, dans l'ordre où les fichiers se terminent.
    pub fn scan(&self, root: impl AsRef<Path>, mut on_event: impl FnMut(ScanEvent, ScanProgress)) -> ScanSummary {
        let started = Instant::now();
        let (files, errors) = self.collect_files(root);
        let mut summary = ScanSummary { failed: errors.len(), ..ScanSummary::default() };
        let progress = ScanProgress { done: 0, total: files.len() };
        for (path, error) in errors {
            on_event(ScanEvent::Failed { path, error }, progress);
        }
        let scanned = self.scan_files(&files, on_event);
        summary.files = scanned.files;
        summary.tracks = scanned.tracks;
        summary.unchanged = scanned.unchanged;
        summary.failed += scanned.failed;
        summary.cancelled = scanned.cancelled;
        summary.elapsed = started.elapsed();
        summary
    }

    /// Lit une liste de fichiers (fichiers signalés par une surveillance du disque, par
    /// exemple), sans filtre d'extension.
    pub fn scan_files(&self, files: &[PathBuf], mut on_event: impl FnMut(ScanEvent, ScanProgress)) -> ScanSummary {
        let started = Instant::now();
        let mut summary = ScanSummary::default();
        let total = files.len();
        let mut record = |outcome: FileOutcome, summary: &mut ScanSummary| {
            summary.files += 1;
            let progress = ScanProgress { done: summary.files, total };
            match outcome {
                FileOutcome::Tracks(tracks) => {
                    summary.tracks += tracks.len();
                    for track in tracks {
                        on_event(ScanEvent::Track(Box::new(track)), progress);
                    }
                }
                FileOutcome::Unchanged(path) => {
                    summary.unchanged += 1;
                    on_event(ScanEvent::Unchanged(path), progress);
                }
                FileOutcome::Failed(path, error) => {
                    summary.failed += 1;
                    on_event(ScanEvent::Failed { path, error }, progress);
                }
            }
        };

        let workers = self.workers.min(total);
        if workers <= 1 {
            for path in files {
                if self.cancel.is_cancelled() {
                    break;
                }
                record(self.scan_one(path), &mut summary);
            }
        } else {
            let next = AtomicUsize::new(0);
            thread::scope(|scope| {
                // File bornée : des travailleurs plus rapides que l'appelant attendent.
                let (sender, receiver) = mpsc::sync_channel(workers * 2);
                for worker in 0..workers {
                    let sender = sender.clone();
                    let next = &next;
                    let spawned = thread::Builder::new().name(format!("library-scan-{worker}")).spawn_scoped(scope, move || {
                        while !self.cancel.is_cancelled() {
                            let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                            if sender.send(self.scan_one(path)).is_err() {
                                break;
                            }
                        }
                    });
                    if spawned.is_err() && worker == 0 {
                        // Aucun thread : repli sur le thread de l'appelant.
                        while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                            if self.cancel.is_cancelled() {
                                break;
                            }
                            record(self.scan_one(path), &mut summary);
                        }
                        break;
                    }
                }
                drop(sender);
                for outcome in receiver {
                    record(outcome, &mut summary);
                }
            });
        }
        summary.cancelled = self.cancel.is_cancelled();
        summary.elapsed = started.elapsed();
        summary
    }

    fn scan_one(&self, path: &Path) -> FileOutcome {
        if let Some(filter) = &self.unchanged {
            match fs::metadata(path) {
                Ok(metadata) => {
                    let stamp = FileStamp { path, size: metadata.len(), modified: metadata.modified().ok() };
                    if filter(&stamp) {
                        return FileOutcome::Unchanged(path.to_path_buf());
                    }
                }
                Err(error) => return FileOutcome::Failed(path.to_path_buf(), error),
            }
        }
        // Un décodeur qui panique sur un fichier corrompu ne doit pas arrêter le scan.
        let areas = self.sacd_areas;
        match std::panic::catch_unwind(|| scan_file_with(path, areas)) {
            Ok(Ok(tracks)) => FileOutcome::Tracks(tracks),
            Ok(Err(error)) => FileOutcome::Failed(path.to_path_buf(), error),
            Err(_) => FileOutcome::Failed(path.to_path_buf(), io::Error::other("Erreur interne pendant la lecture du fichier")),
        }
    }
}

enum FileOutcome {
    Tracks(Vec<LibraryTrack>),
    Unchanged(PathBuf),
    Failed(PathBuf, io::Error),
}

/// Fichier d'un format reconnu à son extension.
pub fn is_audio_file(path: &Path) -> bool {
    expect_audio_format(&path.to_string_lossy()) != AudioFileFormat::Unknown
}
