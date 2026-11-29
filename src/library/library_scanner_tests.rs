use super::*;
use crate::decoder::{SampleFormat, TrackId};
use crate::source::codec::AudioCodec;
use crate::source::format::AudioFileFormat;
use crate::tags::{TagKey, WriteOptions, read_tags, write_tags};
use std::path::{Path, PathBuf};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("karbon-library-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// WAVE 16 bits stéréo 44,1 kHz.
fn wav(path: &Path, frames: usize) {
    let mut data = Vec::with_capacity(frames * 4);
    for index in 0..frames {
        let value = ((index * 37) % 20_000) as i16 - 10_000;
        data.extend_from_slice(&value.to_le_bytes());
        data.extend_from_slice(&(-value).to_le_bytes());
    }
    let mut file = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data".to_vec();
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, file).unwrap();
}

/// Bibliothèque de test : deux fichiers audio lisibles, un caché, un illisible, un texte.
fn library(name: &str) -> TempDir {
    let directory = TempDir::new(name);
    let first = directory.0.join("a.wav");
    wav(&first, 44_100);
    let mut tags = read_tags(&first).unwrap();
    tags.set(TagKey::Title, "Premier");
    tags.set_all(TagKey::Artist, vec!["Artiste A".into(), "Artiste B".into()]);
    tags.set(TagKey::Album, "Album");
    tags.set(TagKey::TrackNumber, "3");
    tags.set(TagKey::TrackTotal, "12");
    tags.set(TagKey::Date, "1997-05-12");
    tags.set(TagKey::Genre, "Jazz");
    tags.set(TagKey::Composer, "Compositeur");
    write_tags(&first, &tags, &WriteOptions::default()).unwrap();
    wav(&directory.0.join("disque 2").join("b.wav"), 22_050);
    wav(&directory.0.join("._a.wav"), 100);
    std::fs::write(directory.0.join("cassé.flac"), b"fLaC pas vraiment").unwrap();
    std::fs::write(directory.0.join("notes.txt"), b"texte").unwrap();
    directory
}

fn run(scanner: &LibraryScanner, root: &Path) -> (Vec<LibraryTrack>, Vec<PathBuf>, Vec<PathBuf>, ScanSummary) {
    let (mut tracks, mut unchanged, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    let mut last = ScanProgress { done: 0, total: 0 };
    let summary = scanner.scan(root, |event, progress| {
        assert!(progress.done >= last.done && progress.done <= progress.total);
        last = progress;
        match event {
            ScanEvent::Track(track) => tracks.push(*track),
            ScanEvent::Unchanged(path) => unchanged.push(path),
            ScanEvent::Failed { path, .. } => failed.push(path),
        }
    });
    tracks.sort_by(|a, b| a.path.cmp(&b.path));
    (tracks, unchanged, failed, summary)
}

#[test]
fn scan_reads_library_columns() {
    let directory = library("columns");
    let (tracks, unchanged, failed, summary) = run(&LibraryScanner::new().workers(3), &directory.0);
    assert_eq!(failed, vec![directory.0.join("cassé.flac")]);
    assert!(unchanged.is_empty());
    assert_eq!((summary.files, summary.tracks, summary.failed, summary.cancelled), (3, 2, 1, false));
    assert_eq!(tracks.len(), 2);

    let first = &tracks[0];
    assert_eq!(first.path, directory.0.join("a.wav"));
    assert_eq!(first.track, TrackId::WHOLE);
    assert_eq!(first.title.as_deref(), Some("Premier"));
    assert_eq!(first.artist.as_deref(), Some("Artiste A; Artiste B"));
    assert_eq!(first.tags.get_all(&TagKey::Artist).len(), 2);
    assert_eq!(first.album.as_deref(), Some("Album"));
    assert_eq!((first.year, first.date.as_deref(), first.genre.as_deref()), (Some(1997), Some("1997-05-12"), Some("Jazz")));
    assert_eq!((first.track_number, first.track_total, first.disc_number), (Some(3), Some(12), None));
    assert_eq!(first.duration_seconds, Some(1.0));
    assert_eq!((first.sample_rate, first.channels, first.bits_per_sample), (44_100, 2, Some(16)));
    assert_eq!(first.sample_format, SampleFormat::Int { bits: 16 });
    assert_eq!((first.format, first.codec), (AudioFileFormat::Wave, AudioCodec::Pcm));
    assert_eq!((first.audio_format.as_str(), first.mime_type.as_str()), ("WAV", "audio/wav"));
    assert_eq!(first.file_size, std::fs::metadata(&first.path).unwrap().len());
    assert!(first.bitrate.is_some_and(|bitrate| bitrate > 1_411_000));
    assert!(first.modified.is_some());
    assert_eq!(first.extra_tags.get("COMPOSER"), Some(&vec!["Compositeur".to_owned()]));
    assert!(!first.extra_tags.contains_key("TITLE"));
    assert_eq!(first.load_cover().unwrap(), None);

    let second = &tracks[1];
    assert_eq!(second.path, directory.0.join("disque 2").join("b.wav"));
    assert_eq!((second.title.as_deref(), second.duration_seconds), (None, Some(0.5)));
}

#[test]
fn scan_skips_unchanged_files() {
    let directory = library("unchanged");
    let known = directory.0.join("a.wav");
    let size = std::fs::metadata(&known).unwrap().len();
    let scanner = LibraryScanner::new().skip_unchanged(move |stamp| stamp.path == known && stamp.size == size && stamp.modified.is_some());
    let (tracks, unchanged, _, summary) = run(&scanner, &directory.0);
    assert_eq!(unchanged, vec![directory.0.join("a.wav")]);
    assert_eq!(tracks.len(), 1);
    assert_eq!((summary.files, summary.tracks, summary.unchanged), (3, 1, 1));
}

#[test]
fn parallel_scan_matches_sequential() {
    let directory = library("parallel");
    for index in 0..20 {
        wav(&directory.0.join("lot").join(format!("{index:02}.wav")), 4_410 + index * 10);
    }
    let (sequential, ..) = run(&LibraryScanner::new().workers(1), &directory.0);
    let (parallel, _, _, summary) = run(&LibraryScanner::new().workers(8), &directory.0);
    assert_eq!(summary.tracks, 22);
    assert_eq!(sequential.len(), parallel.len());
    for (a, b) in sequential.iter().zip(&parallel) {
        assert_eq!((&a.path, a.duration_seconds, a.file_size), (&b.path, b.duration_seconds, b.file_size));
    }
}

#[test]
fn scan_stops_when_cancelled() {
    let directory = library("cancel");
    for index in 0..20 {
        wav(&directory.0.join(format!("{index:02}.wav")), 1_000);
    }
    let scanner = LibraryScanner::new().workers(1);
    let cancel = scanner.cancel_handle();
    let summary = scanner.scan(&directory.0, |_, progress| {
        if progress.done == 2 {
            cancel.cancel();
        }
    });
    assert!(summary.cancelled);
    assert_eq!(summary.files, 2);
}

#[test]
fn collect_files_filters_by_extension() {
    let directory = library("collect");
    let (files, errors) = LibraryScanner::new().collect_files(&directory.0);
    assert!(errors.is_empty());
    let names: Vec<_> = files.iter().map(|path| path.strip_prefix(&directory.0).unwrap().to_path_buf()).collect();
    assert_eq!(names, vec![PathBuf::from("a.wav"), PathBuf::from("cassé.flac"), Path::new("disque 2").join("b.wav")]);
    let (hidden, _) = LibraryScanner::new().include_hidden(true).collect_files(&directory.0);
    assert_eq!(hidden.len(), 4);
    let (_, missing) = LibraryScanner::new().collect_files(directory.0.join("absent"));
    assert_eq!(missing.len(), 1);
}

#[test]
fn sacd_image_expands_to_one_record_per_track() {
    use crate::decoder::TrackArea;
    use crate::decoder::dst::dst_test_encoder::dst_test_signal;
    use crate::decoder::sacd::tests::{FRAME_BYTES, disc_image};
    let directory = TempDir::new("sacd");
    let stereo = dst_test_signal(2, 6 * FRAME_BYTES, 3);
    let multichannel = dst_test_signal(6, 5 * FRAME_BYTES, 4);
    let path = directory.0.join("disque.iso");
    std::fs::write(&path, disc_image(&[(&stereo, false), (&multichannel, false)])).unwrap();

    let tracks = scan_file(&path).unwrap();
    let ids: Vec<String> = tracks.iter().map(|track| track.track.to_string()).collect();
    assert_eq!(ids, ["stereo/1", "stereo/2"], "zone stéréo seulement par défaut");
    let first = &tracks[0];
    assert_eq!((first.format, first.audio_format.as_str(), first.bitrate), (AudioFileFormat::SacdIso, "SACD", None));
    assert_eq!((first.sample_rate, first.channels, first.sample_format), (2_822_400, 2, SampleFormat::Dsd));
    assert_eq!(first.duration_seconds, Some(3.0 / 75.0));
    assert_eq!(tracks[1].duration_seconds, Some(3.0 / 75.0));

    let mut both = Vec::new();
    LibraryScanner::new().sacd_areas(SacdAreas::Both).scan(&directory.0, |event, _| {
        if let ScanEvent::Track(track) = event {
            both.push((track.track.area, track.channels));
        }
    });
    assert_eq!(both, [(TrackArea::Stereo, 2), (TrackArea::Stereo, 2), (TrackArea::Multichannel, 6), (TrackArea::Multichannel, 6)]);
}

#[cfg(feature = "serde")]
#[test]
fn library_track_serializes_to_json() {
    let directory = library("json");
    let track = scan_file(directory.0.join("a.wav")).unwrap().remove(0);
    let json = serde_json::to_value(&track).unwrap();
    assert_eq!(json["title"], "Premier");
    assert_eq!(json["audio_format"], "WAV");
    let back: LibraryTrack = serde_json::from_value(json).unwrap();
    assert_eq!(back, track);
}
