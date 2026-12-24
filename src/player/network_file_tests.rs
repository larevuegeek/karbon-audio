use super::*;

fn file(name: &str, len: usize) -> (PathBuf, Vec<u8>) {
    let path = std::env::temp_dir().join(format!("karbon-network-{}-{name}", std::process::id()));
    let bytes: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

fn wait_loaded(file: &NetworkFile) {
    let mut loading = file.shared.lock();
    while !loading.done {
        loading = file.shared.arrived.wait(loading).unwrap();
    }
}

#[test]
fn a_loaded_file_no_longer_needs_the_share() {
    let (path, expected) = file("whole", 3 * CHUNK + 17);
    let mut source = NetworkFile::open(&path, expected.len() as u64).unwrap();
    wait_loaded(&source);
    std::fs::remove_file(&path).unwrap();
    let mut read = Vec::new();
    source.read_to_end(&mut read).unwrap();
    assert!(read == expected);
    assert_eq!(source.read(&mut [0; 8]).unwrap(), 0);
}

#[test]
fn the_end_is_read_before_it_arrives() {
    let (path, expected) = file("tail", 8 * CHUNK);
    let len = expected.len() as u64;
    // Rien n'arrive jamais : seule la lecture directe peut répondre.
    let mut source = NetworkFile { path: path.clone(), shared: Arc::default(), len, position: 0, direct: (0, Vec::new()) };
    source.seek(SeekFrom::End(-128)).unwrap();
    let mut tail = [0; 128];
    source.read_exact(&mut tail).unwrap();
    assert_eq!(tail[..], expected[expected.len() - 128..]);
    assert_eq!(source.read(&mut tail).unwrap(), 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_reading_error_reaches_the_player_after_what_arrived() {
    let shared = Arc::<Shared>::default();
    *shared.lock() = Loading { bytes: vec![7; 10], done: true, error: Some(io::ErrorKind::ConnectionReset.into()), abandoned: false };
    let mut source = NetworkFile { path: PathBuf::new(), shared, len: 100, position: 0, direct: (0, Vec::new()) };
    let mut buffer = [0; 64];
    assert_eq!(source.read(&mut buffer).unwrap(), 10);
    assert_eq!(source.read(&mut buffer).unwrap_err().kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn network_paths_are_recognised() {
    assert!(!is_network_path(&std::env::temp_dir()));
    #[cfg(windows)]
    for path in [r"\\nas\music\a.flac", r"\\?\UNC\nas\music\a.flac"] {
        assert!(is_network_path(Path::new(path)), "{path}");
    }
    #[cfg(not(windows))]
    assert!(is_network_path(Path::new("/run/user/1000/gvfs/smb-share:server=nas,share=music/a.flac")));
}
