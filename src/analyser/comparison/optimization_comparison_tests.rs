use super::*;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use crate::source::codec::{ac3 as ac3_detector, mpeg_audio as mpeg_audio_detector};
use std::hint::black_box;
use std::io::Cursor;

fn random_bytes(length: usize, mut seed: u32) -> Vec<u8> {
    (0..length)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect()
}

fn mpeg_file(offset: usize) -> Vec<u8> {
    let mut bytes = vec![0; offset + 1800];
    for (position, header) in [
        (offset, [0xFF, 0xFB, 0x90, 0x64]),
        (offset + 417, [0xFF, 0xFB, 0xA2, 0x64]),
        (offset + 940, [0xFF, 0xFB, 0x90, 0x64]),
    ] {
        bytes[position..position + 4].copy_from_slice(&header);
    }
    bytes
}

fn ac3_file(code: u8, lengths: [usize; 2], little: bool) -> Vec<u8> {
    let mut bytes = vec![0; 8192];
    for (index, position) in [0, lengths[0], lengths[0] + lengths[1]]
        .into_iter()
        .enumerate()
    {
        let code = if code == 0x40 && index == 1 {
            0x41
        } else {
            code
        };
        let mut header = [0x0B, 0x77, 0, 0, code, 8 << 3, 0xE0, 0];
        if little {
            for word in header.chunks_exact_mut(2) {
                word.swap(0, 1);
            }
        }
        bytes[position..position + 8].copy_from_slice(&header);
    }
    bytes
}

#[test]
fn mpeg_parser_matches_the_reference_for_all_sync_header_fields() {
    // Tous les bits des trois octets suivant FF, avec les 32 valeurs de sync possibles.
    // 2 097 152 combinaisons : versions, layers, débit, fréquence, padding et emphase.
    for second in 0xE0..=0xFF {
        for third in 0..=255 {
            for fourth in 0..=255 {
                let bytes = [0xFF, second, third, fourth];
                let actual = mpeg_audio_detector::frame_hint(&bytes).map(|hint| {
                    (
                        hint.version_bits,
                        hint.layer,
                        hint.bitrate,
                        hint.sample_rate,
                        hint.length,
                    )
                });
                assert_eq!(
                    actual,
                    optimization_baseline::mpeg_hint(&bytes),
                    "{bytes:02X?}"
                );
            }
        }
    }
    for length in 0..4 {
        assert!(mpeg_audio_detector::frame_hint(&[0xFF; 4][..length]).is_none());
    }
    // La priorité historique des autres formats est préservée sur les tranches longues.
    let mut ambiguous = b"\xFF\xFB\x90\x00ftypM4A \0\0\0\0".to_vec();
    for length in 4..=ambiguous.len() {
        let actual = mpeg_audio_detector::frame_hint(&ambiguous[..length]).map(|hint| {
            (
                hint.version_bits,
                hint.layer,
                hint.bitrate,
                hint.sample_rate,
                hint.length,
            )
        });
        assert_eq!(
            actual,
            optimization_baseline::mpeg_hint(&ambiguous[..length])
        );
    }
    ambiguous[0] = 0;
    assert!(mpeg_audio_detector::frame_hint(&ambiguous[..4]).is_none());
}

#[test]
fn mpeg_search_matches_reference_on_noise_false_candidates_vbr_and_boundaries() {
    let mut cases = vec![vec![], vec![0; 65536], vec![0xFF; 65536]];
    for seed in 1..=8 {
        cases.push(random_bytes(65536, seed));
    }
    for offset in [0, 1, 16, 1034, 64000] {
        let mut bytes = mpeg_file(offset);
        if offset >= 4 {
            bytes[..4].copy_from_slice(&[0xFF, 0xFF, 0x8A, 0x38]);
        }
        let mut limits = vec![0, 1, 3, bytes.len()];
        for position in [offset, offset + 417, offset + 940] {
            for extra in 0..=4 {
                limits.push(position + extra);
            }
        }
        for length in limits {
            assert_eq!(
                mpeg_audio_detector::find_mpeg_frame_sequence(&bytes[..length]),
                optimization_baseline::mpeg_sequence(&bytes[..length]),
                "offset={offset} longueur={length}"
            );
        }
        assert_eq!(
            mpeg_audio_detector::find_mpeg_frame_sequence(&bytes),
            Some([offset, offset + 417, offset + 940])
        );
        cases.push(bytes);
    }
    for bytes in cases {
        assert_eq!(
            mpeg_audio_detector::find_mpeg_frame_sequence(&bytes),
            optimization_baseline::mpeg_sequence(&bytes)
        );
    }
}

#[test]
fn ac3_confirmation_matches_reference_with_padding_byte_order_and_damaged_headers() {
    for (code, lengths) in [
        (0x1E, [1792, 1792]),
        (0x40, [138, 140]),
        (0xA4, [3840, 3840]),
    ] {
        for little in [false, true] {
            let bytes = ac3_file(code, lengths, little);
            assert!(ac3_detector::has_ac3_frame_sequence(&bytes));
            let positions = [0, lengths[0], lengths[0] + lengths[1]];
            for position in positions {
                for extra in 0..=8 {
                    let end = position + extra;
                    assert_eq!(
                        ac3_detector::has_ac3_frame_sequence(&bytes[..end]),
                        optimization_baseline::ac3_sequence(&bytes[..end])
                    );
                }
                for index in 0..8 {
                    for value in [0, 0xFF, 0x40, 0x58, 0x77] {
                        let mut damaged = bytes.clone();
                        damaged[position + index] = value;
                        assert_eq!(
                            ac3_detector::has_ac3_frame_sequence(&damaged),
                            optimization_baseline::ac3_sequence(&damaged)
                        );
                    }
                }
            }
        }
    }
}

fn measure_memory(bytes: &[u8], before: bool) -> Measurement {
    measure_memory_stage(bytes, before, Stage::Cpu)
}

fn measure_memory_stage(bytes: &[u8], before: bool, stage: Stage) -> Measurement {
    let mut accesses = Accesses::default();
    let source = CountedSource {
        inner: Cursor::new(bytes),
        accesses: &mut accesses,
        phases: None,
    };
    let result = read_variant(stage, before, source);
    Measurement {
        result,
        accesses,
        elapsed: Duration::ZERO,
        phases: None,
    }
}

#[test]
fn v2_preserves_results_and_byte_limits_while_reducing_reads() {
    let mut cases = vec![vec![], b"-1.07dB".to_vec(), b"fLaC\0\0\0\x22".to_vec()];
    for length in [
        15, 16, 17, 32, 8191, 8192, 8193, 65535, 65536, 65537, 100000,
    ] {
        cases.push(vec![0; length]);
    }
    for offset in [0, 1034] {
        let mut bytes = mpeg_file(offset);
        bytes.resize(100000, 0);
        cases.push(bytes);
    }
    cases.push(ac3_file(0x1E, [1792, 1792], false));
    cases.push(ac3_file(0x40, [138, 140], true));
    let mut tagged = b"ID3\x03\0\0\0\0\x08\0".to_vec();
    tagged.resize(1034, 0);
    tagged.extend(mpeg_file(1034));
    cases.push(tagged);
    for bytes in cases {
        let before = measure_memory_stage(&bytes, true, Stage::Io);
        let after = measure_memory_stage(&bytes, false, Stage::Io);
        assert!(
            same_result(&before.result, &after.result),
            "{:?} / {:?}",
            before.result,
            after.result
        );
        assert!(Stage::Io.valid_accesses(before.accesses, after.accesses));
    }
    let bytes = vec![0; 100000];
    let before = measure_memory_stage(&bytes, true, Stage::Io);
    let after = measure_memory_stage(&bytes, false, Stage::Io);
    assert_eq!(after.accesses.bytes, 65536);
    assert_eq!(after.accesses.reads, 2); // 16 octets initiaux + 65520 restants.
    assert!(before.accesses.reads > after.accesses.reads);
}

struct Fragmented {
    cursor: Cursor<Vec<u8>>,
    interrupted: bool,
    fail: bool,
}

impl Read for Fragmented {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let position = self.cursor.position();
        if position == 37 && !self.interrupted {
            self.interrupted = true;
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        if self.fail && position >= 1234 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "erreur de lecture injectée à 1234",
            ));
        }
        let mut length = buffer.len().min(7);
        for boundary in [37, if self.fail { 1234 } else { u64::MAX }] {
            if position < boundary {
                length = length.min((boundary - position) as usize);
            }
        }
        self.cursor.read(&mut buffer[..length])
    }
}

impl Seek for Fragmented {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

#[test]
fn v2_handles_partial_reads_interruptions_errors_and_nonzero_start() {
    for fail in [false, true] {
        let run = |before| {
            let mut accesses = Accesses::default();
            let mut cursor = Cursor::new(vec![0; 70000]);
            cursor.set_position(5);
            let mut source = CountedSource {
                inner: Fragmented {
                    cursor,
                    interrupted: false,
                    fail,
                },
                accesses: &mut accesses,
                phases: None,
            };
            let result = read_variant(Stage::Io, before, &mut source);
            let end = source.inner.cursor.position();
            assert!(source.inner.interrupted);
            (result, accesses, end)
        };
        let (before, before_accesses, before_end) = run(true);
        let (after, after_accesses, after_end) = run(false);
        assert!(same_result(&before, &after));
        assert!(Stage::Io.valid_accesses(before_accesses, after_accesses));
        assert_eq!(before_end, after_end);
        assert_eq!(after_end, if fail { 1234 } else { 5 + 65536 });
        if fail {
            assert_eq!(after.unwrap_err().kind(), io::ErrorKind::Other);
        }
    }
}

#[test]
fn v2_validation_allows_read_count_changes_but_rejects_byte_or_seek_changes() {
    let paths = [PathBuf::from("fixture")];
    let old_accesses = Accesses {
        bytes: 65536,
        reads: 15,
        ..Default::default()
    };
    let before = one_pass(analysis(AudioCodec::Mp3), old_accesses);
    let new_accesses = Accesses {
        reads: 2,
        ..old_accesses
    };
    let after = one_pass(analysis(AudioCodec::Mp3), new_accesses);
    let mut validation = Validation {
        stage: Stage::Io,
        ..Default::default()
    };
    validation.check(&paths, "Test", &before, &after, None);
    assert!(validation.passed());
    assert_eq!(validation.access_differences, 1);
    assert_eq!(validation.unexpected_access_differences, 0);
    for accesses in [
        Accesses {
            bytes: 65535,
            ..new_accesses
        },
        Accesses {
            seeks: 1,
            ..new_accesses
        },
        Accesses {
            positions: 1,
            ..new_accesses
        },
    ] {
        let after = one_pass(analysis(AudioCodec::Mp3), accesses);
        let mut validation = Validation {
            stage: Stage::Io,
            ..Default::default()
        };
        validation.check(&paths, "Test", &before, &after, None);
        assert!(!validation.passed());
        assert_eq!(validation.unexpected_access_differences, 1);
    }
}

#[test]
fn complete_readers_keep_identical_results_errors_and_accesses() {
    let mut cases = vec![
        vec![],
        b"-1.07dB".to_vec(),
        vec![0; 65536],
        random_bytes(70000, 1234),
        mpeg_file(0),
        mpeg_file(1034),
    ];
    cases.push(b"fLaC\0\0\0\x22".to_vec());
    cases.push(b"ID3\x03\0\0\x7F\x7F\x7F\x7F".to_vec());
    cases.push(b"ID3\x03\0\0\x80\0\0\0".to_vec());
    let mut tagged = b"ID3\x03\0\0\0\0\x08\0".to_vec();
    tagged.resize(1034, 0);
    tagged.extend(mpeg_file(1034));
    cases.push(tagged);
    for (code, lengths) in [
        (0x1E, [1792, 1792]),
        (0x40, [138, 140]),
        (0xA4, [3840, 3840]),
    ] {
        cases.push(ac3_file(code, lengths, false));
        cases.push(ac3_file(code, lengths, true));
    }
    for bytes in cases {
        let before = measure_memory(&bytes, true);
        let after = measure_memory(&bytes, false);
        assert!(
            same_result(&before.result, &after.result),
            "{:?} / {:?}",
            before.result,
            after.result
        );
        assert_eq!(before.accesses, after.accesses);
    }
}

fn one_pass(result: io::Result<AudioAnalysis>, accesses: Accesses) -> Pass {
    let mut pass = Pass::new(1);
    pass.push(Measurement {
        result,
        accesses,
        elapsed: Duration::from_nanos(10),
        phases: None,
    });
    pass
}

fn analysis(codec: AudioCodec) -> io::Result<AudioAnalysis> {
    Ok(AudioAnalysis {
        format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
        codec,
    })
}

#[test]
fn statistics_report_even_and_odd_medians_and_do_not_hide_slowdowns() {
    let ns = Duration::from_nanos;
    assert_eq!(median(vec![ns(9), ns(1), ns(3), ns(5)]), ns(4));
    assert_eq!(median(vec![ns(9), ns(1), ns(3)]), ns(3));
    assert_eq!(gain(ns(100), ns(50)), "+50.00 %");
    assert_eq!(gain(ns(100), ns(200)), "-100.00 %");
    assert_eq!(gain(Duration::ZERO, ns(10)), "n/a");
}

#[test]
fn validation_rejects_codec_access_and_error_changes_and_detects_instability() {
    let paths = [PathBuf::from("fixture")];
    let before = one_pass(analysis(AudioCodec::Mp3), Accesses::default());
    for after in [
        one_pass(
            Ok(AudioAnalysis {
                format: AudioFormatResult::Candidate(AudioFileFormat::MpegAudio),
                codec: AudioCodec::Mp3,
            }),
            Accesses::default(),
        ),
        one_pass(analysis(AudioCodec::Mp1), Accesses::default()),
        one_pass(
            analysis(AudioCodec::Mp3),
            Accesses {
                reads: 1,
                ..Default::default()
            },
        ),
        one_pass(
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "nouvelle erreur",
            )),
            Accesses::default(),
        ),
    ] {
        let mut validation = Validation::default();
        validation.check(&paths, "Test", &before, &after, None);
        assert!(!validation.passed());
        assert_eq!(validation.files.len(), 1);
    }
    let changed_before = one_pass(analysis(AudioCodec::Mp1), Accesses::default());
    let changed_after = one_pass(analysis(AudioCodec::Mp1), Accesses::default());
    let mut validation = Validation::default();
    validation.check(
        &paths,
        "Test",
        &changed_before,
        &changed_after,
        Some((&before, &before)),
    );
    assert_eq!(validation.unstable, 1);
    assert!(!validation.passed());
    let mut incomplete = Validation::default();
    incomplete.check(&paths, "Test", &before, &Pass::new(0), None);
    assert!(!incomplete.passed());
    assert_eq!(incomplete.incomplete, 1);
    let error = || {
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "erreur déjà présente",
        ))
    };
    let (before, after) = (
        one_pass(error(), Accesses::default()),
        one_pass(error(), Accesses::default()),
    );
    let mut validation = Validation::default();
    validation.check(&paths, "Test", &before, &after, None);
    assert!(validation.passed());
    assert!(!same_result(
        &error(),
        &Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "autre message"
        ))
    ));
}

#[test]
fn records_a_real_paired_scan_with_all_files_and_zero_differences() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "rustmusic-optimization-test-{}-{stamp}",
        std::process::id()
    ));
    let corpus = root.join("corpus");
    fs::create_dir_all(&corpus).unwrap();
    fs::write(corpus.join("audio.mp3"), mpeg_file(1034)).unwrap();
    fs::write(
        corpus.join("texte.txt"),
        b"Texte suffisamment long pour la detection",
    )
    .unwrap();
    fs::write(corpus.join("vide"), []).unwrap();
    let path = run(&corpus, &root.join("logs")).unwrap();
    let report = fs::read_to_string(path).unwrap();
    assert!(report.contains("Fichiers : 3"));
    assert!(report.contains("zéro régression observée"));
    assert!(report.contains("Detected(MpegAudio)"));
    assert!(report.contains("Erreur(UnexpectedEof)"));
    assert!(report.contains("texte.txt"));
    assert!(report.contains("vide"));
    assert!(report.contains("Profilage détaillé séparé"));
    assert!(report.contains("fermeture"));
    let path = run_stage(&corpus, &root.join("logs"), Stage::Io).unwrap();
    let report = fs::read_to_string(path).unwrap();
    assert!(report.contains("v2 regroupement des lectures"));
    assert!(report.contains("zéro régression observée"));
    assert!(report.contains("Accès inattendus : 0"));
    let file = corpus.join("texte.txt");
    let normal = measure(&file, false, Stage::Io, false);
    let detailed = measure(&file, false, Stage::Io, true);
    assert!(normal.phases.is_none());
    assert!(same_result(&normal.result, &detailed.result));
    assert_eq!(normal.accesses, detailed.accesses);
    assert!(detailed.phases.unwrap().accounted() <= detailed.elapsed);
    let missing = measure(&corpus.join("absent"), false, Stage::Io, true);
    assert_eq!(missing.result.unwrap_err().kind(), io::ErrorKind::NotFound);
    let phases = missing.phases.unwrap();
    assert_eq!(
        phases.read + phases.seek + phases.position + phases.analysis + phases.close,
        Duration::ZERO
    );
    assert!(phases.accounted() <= missing.elapsed);
    // Suppression limitée au répertoire temporaire unique créé par ce test.
    fs::remove_dir_all(root).unwrap();
}

fn time_operation<T>(iterations: usize, mut operation: impl FnMut() -> T) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(operation());
    }
    start.elapsed()
}

#[test]
#[ignore = "Mesure CPU dédiée : lancer explicitement avec --release et --nocapture"]
fn cpu_before_after() {
    let cases = [
        (
            "Recherche MPEG, bruit 64 Kio",
            random_bytes(65536, 1234),
            128,
        ),
        ("Recherche MPEG, préfixe 1034 octets", mpeg_file(1034), 4096),
    ];
    println!(
        "CPU seul, mêmes octets en mémoire, allocations et disque exclus. Médianes de six séries, ordre alterné ; black_box entrées et résultats. Aucun gain minimal imposé."
    );
    for (label, bytes, iterations) in cases {
        assert_eq!(
            optimization_baseline::mpeg_sequence(&bytes),
            mpeg_audio_detector::find_mpeg_frame_sequence(&bytes)
        );
        black_box(optimization_baseline::mpeg_sequence(black_box(&bytes)));
        black_box(mpeg_audio_detector::find_mpeg_frame_sequence(black_box(
            &bytes,
        )));
        let (mut old_times, mut new_times) = (Vec::new(), Vec::new());
        for round in 0..SAMPLES {
            let old = || {
                time_operation(iterations, || {
                    optimization_baseline::mpeg_sequence(black_box(&bytes))
                })
            };
            let new = || {
                time_operation(iterations, || {
                    mpeg_audio_detector::find_mpeg_frame_sequence(black_box(&bytes))
                })
            };
            let (old_time, new_time) = if round % 2 == 0 {
                (old(), new())
            } else {
                let new_time = new();
                (old(), new_time)
            };
            old_times.push(old_time);
            new_times.push(new_time);
        }
        let (before, after) = (median(old_times), median(new_times));
        println!(
            "{label} : AVANT {:?}/appel ; APRÈS {:?}/appel ; gain {}",
            before / iterations as u32,
            after / iterations as u32,
            gain(before, after)
        );
    }
    let bytes = ac3_file(0x1E, [1792, 1792], false);
    let iterations = 200_000;
    let (mut old_times, mut new_times) = (Vec::new(), Vec::new());
    for round in 0..SAMPLES {
        let old = || {
            time_operation(iterations, || {
                optimization_baseline::ac3_sequence(black_box(&bytes))
            })
        };
        let new = || {
            time_operation(iterations, || {
                ac3_detector::has_ac3_frame_sequence(black_box(&bytes))
            })
        };
        let (before, after) = if round % 2 == 0 {
            (old(), new())
        } else {
            let after = new();
            (old(), after)
        };
        old_times.push(before);
        new_times.push(after);
    }
    let (before, after) = (median(old_times), median(new_times));
    println!(
        "Confirmation AC-3 : AVANT {:?}/appel ; APRÈS {:?}/appel ; gain {}",
        before / iterations as u32,
        after / iterations as u32,
        gain(before, after)
    );
}
