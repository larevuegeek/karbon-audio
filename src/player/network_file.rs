//! Fichier d'un partage réseau, lu en mémoire en tâche de fond pendant qu'on le joue : la
//! lecture commence tout de suite, puis le partage n'est plus sollicité. Sous Windows, un
//! fichier tenu ouvert sur un partage ne peut pas être remplacé (écriture de ses tags).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

const CHUNK: usize = 1 << 20;
/// Lecture directe, loin de ce qui est arrivé (tags de fin, déplacement).
const DIRECT: usize = 256 << 10;
/// En deçà de cette distance, attendre l'octet coûte moins qu'une ouverture.
const NEAR: u64 = 2 * CHUNK as u64;

#[derive(Default)]
struct Loading {
    bytes: Vec<u8>,
    done: bool,
    error: Option<io::Error>,
    /// Plus personne ne lit : le chargement s'arrête.
    abandoned: bool,
}

#[derive(Default)]
struct Shared {
    loading: Mutex<Loading>,
    arrived: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Loading> {
        self.loading.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct NetworkFile {
    path: PathBuf,
    shared: Arc<Shared>,
    len: u64,
    position: u64,
    /// Dernière lecture directe : sa position et ses octets.
    direct: (u64, Vec<u8>),
}

impl NetworkFile {
    /// Ouvre `path` (`len` octets) et commence à le charger.
    pub fn open(path: &Path, len: u64) -> io::Result<Self> {
        let file = File::open(path)?;
        let shared = Arc::new(Shared::default());
        let target = Arc::clone(&shared);
        std::thread::Builder::new().name("karbon-audio-network".into()).spawn(move || load(file, len, &target))?;
        Ok(Self { path: path.to_path_buf(), shared, len, position: 0, direct: (0, Vec::new()) })
    }

    /// Lecture à part : le fichier est rouvert le temps de lire, jamais gardé.
    fn read_direct(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let (start, bytes) = &self.direct;
        if !(*start..*start + bytes.len() as u64).contains(&self.position) {
            let mut file = File::open(&self.path)?;
            file.seek(SeekFrom::Start(self.position))?;
            let mut bytes = Vec::with_capacity(DIRECT);
            file.take(DIRECT as u64).read_to_end(&mut bytes)?;
            self.direct = (self.position, bytes);
        }
        let (start, bytes) = &self.direct;
        let count = copy(&bytes[(self.position - start) as usize..], buffer);
        self.position += count as u64;
        Ok(count)
    }
}

fn copy(from: &[u8], to: &mut [u8]) -> usize {
    let count = from.len().min(to.len());
    to[..count].copy_from_slice(&from[..count]);
    count
}

fn load(mut file: File, len: u64, shared: &Shared) {
    let mut chunk = vec![0; CHUNK];
    shared.lock().bytes.reserve_exact(usize::try_from(len).unwrap_or(0));
    loop {
        let read = file.read(&mut chunk);
        if matches!(&read, Err(error) if error.kind() == io::ErrorKind::Interrupted) {
            continue;
        }
        // Lâché avant d'annoncer la fin : le fichier est libre dès que `done` est vu.
        let finished = !matches!(read, Ok(count) if count > 0);
        if finished {
            drop(file);
            let mut loading = shared.lock();
            loading.done = true;
            loading.error = read.err();
            shared.arrived.notify_all();
            return;
        }
        let mut loading = shared.lock();
        if loading.abandoned {
            return;
        }
        loading.bytes.extend_from_slice(&chunk[..read.unwrap_or(0)]);
        shared.arrived.notify_all();
    }
}

impl Read for NetworkFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.len {
            return Ok(0);
        }
        let shared = Arc::clone(&self.shared);
        let mut loading = shared.lock();
        loop {
            let arrived = loading.bytes.len() as u64;
            if self.position < arrived {
                let count = copy(&loading.bytes[self.position as usize..], buffer);
                self.position += count as u64;
                return Ok(count);
            }
            if let Some(error) = &loading.error {
                return Err(io::Error::new(error.kind(), error.to_string()));
            }
            if loading.done {
                return Ok(0);
            }
            if self.position - arrived > NEAR {
                drop(loading);
                return self.read_direct(buffer);
            }
            loading = shared.arrived.wait(loading).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Seek for NetworkFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => self.len.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Position avant le début du fichier"))?;
        Ok(self.position)
    }
}

impl Drop for NetworkFile {
    fn drop(&mut self) {
        self.shared.lock().abandoned = true;
    }
}

/// Chemin d'un partage réseau : adresse UNC ou lecteur Windows monté, GVFS sous Linux.
#[cfg(windows)]
pub(super) fn is_network_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    /// `DRIVE_REMOTE` de `GetDriveTypeW`.
    const REMOTE: u32 = 4;
    let Ok(path) = std::path::absolute(path) else { return false };
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
            // SAFETY : chaîne UTF-16 terminée par un zéro, seulement lue pendant l'appel.
            unsafe { GetDriveTypeW(root.as_ptr()) == REMOTE }
        }
        _ => false,
    }
}

#[cfg(not(windows))]
pub(super) fn is_network_path(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "gvfs" || part.as_os_str() == ".gvfs")
}

#[cfg(test)]
#[path = "network_file_tests.rs"]
mod tests;
