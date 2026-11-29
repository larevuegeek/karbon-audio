//! Exécution bornée : un fichier par travailleur, résultats remis dans l'ordre d'entrée.
//! Un travailleur unique utilise une boucle séquentielle, sans file ni nouveau thread.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

const MAX_WORKERS: usize = 4;

struct CancelOnPanic<'a>(&'a AtomicBool);

impl Drop for CancelOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, Ordering::Release);
        }
    }
}

pub(super) fn scan_files<T: Send>(
    paths: &[PathBuf],
    workers: usize,
    operation: &(impl Fn(&Path) -> T + Sync),
    progress: &mut impl FnMut(usize, usize),
) -> io::Result<Vec<T>> {
    if !(1..=MAX_WORKERS).contains(&workers) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Le nombre de travailleurs doit être compris entre 1 et 4",
        ));
    }
    progress(0, paths.len());
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let workers = workers.min(paths.len());
    if workers == 1 {
        let mut results = Vec::with_capacity(paths.len());
        for path in paths {
            results.push(operation(path));
            progress(results.len(), paths.len());
        }
        return Ok(results);
    }

    let next = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(workers);
        let mut handles = Vec::with_capacity(workers);
        let mut failure = None;
        for worker in 0..workers {
            let sender = sender.clone();
            let next = &next;
            let cancelled = &cancelled;
            match thread::Builder::new()
                .name(format!("audio-scan-{worker}"))
                .spawn_scoped(scope, move || {
                    let _cancel_on_panic = CancelOnPanic(cancelled);
                    while !cancelled.load(Ordering::Acquire) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(index) else {
                            break;
                        };
                        let result = operation(path);
                        if sender.send((index, result)).is_err() {
                            break;
                        }
                    }
                }) {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    failure = Some(error);
                    cancelled.store(true, Ordering::Release);
                    break;
                }
            }
        }
        drop(sender);
        let mut slots: Vec<Option<T>> = (0..paths.len()).map(|_| None).collect();
        let mut done = 0;
        while failure.is_none() && done < paths.len() {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok((index, result)) => {
                    match slots.get_mut(index) {
                        Some(slot) if slot.is_none() => {
                            *slot = Some(result);
                            done += 1;
                        }
                        _ => {
                            failure = Some(io::Error::other("Résultat dupliqué ou hors limites"));
                        }
                    }
                    progress(done, paths.len());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => progress(done, paths.len()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    failure = Some(io::Error::other("Scan parallèle incomplet"));
                }
            }
        }
        cancelled.store(true, Ordering::Release);
        // Débloquer aussi un travailleur qui attendrait de transmettre son résultat.
        drop(receiver);
        for handle in handles {
            if handle.join().is_err() {
                failure = Some(io::Error::other("Un travailleur audio a paniqué"));
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        slots
            .into_iter()
            .map(|slot| slot.ok_or_else(|| io::Error::other("Résultat audio manquant")))
            .collect()
    })
}

#[cfg(test)]
#[path = "tests/parallel_audio_scan_tests.rs"]
mod tests;
