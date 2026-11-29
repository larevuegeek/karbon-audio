use std::fs;
use std::path::{Path, PathBuf};
use std::io::Result;

pub(crate) fn collect_audio_files_with_progress(
    directory: &Path,
    paths: &mut Vec<PathBuf>,
    progress: &mut impl FnMut(usize),
) -> Result<()> {
    progress(paths.len());
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();

        // Ne pas suivre les liens : ils peuvent ramener vers un dossier déjà visité.
        if file_type.is_symlink() {
            continue;
        }

        if file_type.is_dir() {
            collect_audio_files_with_progress(&path, paths, progress)?;
        } else if file_type.is_file() {
            paths.push(path);
            progress(paths.len());
        }
    }

    Ok(())
}