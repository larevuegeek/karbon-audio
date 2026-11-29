use super::*;
use std::sync::Barrier;

fn paths(count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|index| PathBuf::from(index.to_string()))
        .collect()
}

#[test]
fn bounds_concurrency_processes_every_file_once_and_preserves_order() {
    for workers in [1, 2, 4] {
        let files = paths(12);
        let gate = Barrier::new(workers);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let calls: Vec<_> = (0..files.len()).map(|_| AtomicUsize::new(0)).collect();
        let mut updates = Vec::new();
        let results = scan_files(
            &files,
            workers,
            &|path| {
                let index: usize = path.to_str().unwrap().parse().unwrap();
                calls[index].fetch_add(1, Ordering::Relaxed);
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                gate.wait();
                thread::yield_now();
                active.fetch_sub(1, Ordering::SeqCst);
                index
            },
            &mut |done, total| updates.push((done, total)),
        )
        .unwrap();
        assert_eq!(results, (0..files.len()).collect::<Vec<_>>());
        assert_eq!(peak.load(Ordering::SeqCst), workers);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(calls.iter().all(|count| count.load(Ordering::Relaxed) == 1));
        assert_eq!(updates.first(), Some(&(0, files.len())));
        assert_eq!(updates.last(), Some(&(files.len(), files.len())));
        assert!(updates.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    }
}

#[test]
fn rejects_invalid_limits_and_handles_empty_or_smaller_corpora() {
    for workers in [0, 5, usize::MAX] {
        assert_eq!(
            scan_files(&paths(1), workers, &|_| 0, &mut |_, _| {})
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(
        scan_files(&[], 4, &|_| 0, &mut |_, _| {})
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        scan_files(&paths(1), 4, &|_| 42, &mut |_, _| {}).unwrap(),
        [42]
    );
}

#[test]
fn retains_per_file_errors_without_stopping_other_files() {
    let results = scan_files(
        &paths(12),
        4,
        &|path| {
            if path == Path::new("3") {
                Err(io::Error::from(io::ErrorKind::NotFound))
            } else {
                Ok(path.to_path_buf())
            }
        },
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(results.len(), 12);
    assert_eq!(
        results[3].as_ref().unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 11);
}

#[test]
fn reports_worker_panics_and_joins_all_workers_before_returning() {
    let active = AtomicUsize::new(0);
    struct Active<'a>(&'a AtomicUsize);
    impl Drop for Active<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let result = scan_files(
        &paths(16),
        4,
        &|path| {
            active.fetch_add(1, Ordering::SeqCst);
            let _active = Active(&active);
            assert_ne!(path, Path::new("0"), "panique injectée");
            path.to_path_buf()
        },
        &mut |_, _| {},
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}
