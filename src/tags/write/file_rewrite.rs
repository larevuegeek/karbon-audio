//! Écriture d'un fichier existant, en deux modes :
//!
//! - sur place : quelques zones remplacées à leur position (tags tenant dans l'espace de
//!   l'ancien, remplissage compris) ; rien d'autre n'est touché ;
//! - réécriture atomique : le nouveau contenu est écrit dans un fichier temporaire du même
//!   dossier, synchronisé sur le disque, puis renommé par-dessus l'original. Une erreur en
//!   cours de route laisse l'original intact et supprime le temporaire.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Tampon de copie de l'audio.
const COPY_BUFFER: usize = 1 << 20;
/// Renommage final : essais, et première attente (doublée : 40 à 320 ms, 600 ms en tout). Un
/// indexeur ou un antivirus qui vient d'ouvrir le fichier le garde un instant.
const RENAME_ATTEMPTS: u32 = 5;
const RENAME_BACKOFF_MS: u64 = 40;

/// Zones à remplacer sur place : (position, octets). La longueur du fichier ne change pas.
pub(crate) fn patch_in_place(path: &Path, patches: &[(u64, Vec<u8>)]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    for (position, bytes) in patches {
        if position + bytes.len() as u64 > len {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Écriture sur place au-delà de la fin du fichier"));
        }
        file.seek(SeekFrom::Start(*position))?;
        file.write_all(bytes)?;
    }
    file.sync_data()
}

/// Zones remplacées sur place, puis fin du fichier réécrite à partir de `tail_start` (le
/// fichier s'allonge ou raccourcit). Rien avant `tail_start` ne bouge : une coupure pendant
/// l'écriture ne peut abîmer que les tags de fin, jamais l'audio.
pub(crate) fn patch_with_tail(path: &Path, patches: &[(u64, Vec<u8>)], tail_start: u64, tail: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    if tail_start > len || patches.iter().any(|(position, bytes)| position + bytes.len() as u64 > tail_start) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Écriture sur place au-delà du début de la fin"));
    }
    for (position, bytes) in patches {
        file.seek(SeekFrom::Start(*position))?;
        file.write_all(bytes)?;
    }
    file.seek(SeekFrom::Start(tail_start))?;
    file.write_all(tail)?;
    file.set_len(tail_start + tail.len() as u64)?;
    file.sync_all()
}

/// Nom du fichier temporaire, caché, à côté de l'original.
fn temporary_path(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Chemin sans nom de fichier"))?;
    let mut temporary = std::ffi::OsString::from(".");
    temporary.push(name);
    temporary.push(format!(".{}.karbon-tmp", std::process::id()));
    Ok(path.with_file_name(temporary))
}

/// Réécrit `path` : `build` reçoit l'original (lecture) et le fichier temporaire.
pub(crate) fn rewrite_atomically(path: &Path, build: impl FnOnce(&mut File, &mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    let temporary = temporary_path(path)?;
    let result = (|| {
        let mut original = File::open(path)?;
        if original.metadata()?.permissions().readonly() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Fichier en lecture seule"));
        }
        let output = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let mut writer = BufWriter::with_capacity(COPY_BUFFER, output);
        build(&mut original, &mut writer)?;
        let output = writer.into_inner().map_err(io::IntoInnerError::into_error)?;
        output.sync_all()?;
        drop(output);
        // Droits de l'original gardés (au mieux)
        let _ = fs::set_permissions(&temporary, original.metadata()?.permissions());
        drop(original);
        rename_with_retry(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Renomme en réessayant brièvement ; un refus durable remonte après 600 ms.
fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if attempt + 1 >= RENAME_ATTEMPTS => return Err(error),
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(RENAME_BACKOFF_MS << attempt));
                attempt += 1;
            }
        }
    }
}

/// Attribut lecture seule levé le temps d'une écriture : les droits d'origine, à remettre
/// ensuite (`None` : fichier déjà inscriptible).
pub(crate) fn lift_read_only(path: &Path) -> io::Result<Option<fs::Permissions>> {
    let original = fs::metadata(path)?.permissions();
    if !original.readonly() {
        return Ok(None);
    }
    fs::set_permissions(path, writable(&original))?;
    Ok(Some(original))
}

/// Droits avec l'écriture pour le propriétaire seulement (`set_readonly(false)` l'ouvrirait
/// à tous sous Unix).
#[cfg(unix)]
fn writable(permissions: &fs::Permissions) -> fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    fs::Permissions::from_mode(permissions.mode() | 0o200)
}

#[cfg(not(unix))]
fn writable(permissions: &fs::Permissions) -> fs::Permissions {
    let mut permissions = permissions.clone();
    permissions.set_readonly(false);
    permissions
}

/// Copie `len` octets de `source` à partir de `start`.
pub(crate) fn copy_range(source: &mut File, start: u64, len: u64, output: &mut dyn Write) -> io::Result<()> {
    source.seek(SeekFrom::Start(start))?;
    let copied = io::copy(&mut source.take(len), output)?;
    if copied != len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Fichier raccourci pendant la réécriture"));
    }
    Ok(())
}

/// Octets `[start, start + len)` du fichier.
pub(crate) fn read_range(source: &mut (impl Read + Seek), start: u64, len: u64) -> io::Result<Vec<u8>> {
    let len = usize::try_from(len).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Zone trop grande"))?;
    let mut bytes = vec![0u8; len];
    source.seek(SeekFrom::Start(start))?;
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}
