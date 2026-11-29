use super::*;
use crate::analyser::AudioAnalysis;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "rustmusic-parallel-test-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn corpus(&self) -> PathBuf {
        let directory = self.0.join("corpus");
        fs::create_dir_all(&directory).unwrap();
        let mut mpeg = vec![0; 12000];
        for position in [1034, 1451, 1868] {
            mpeg[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        }
        fs::write(directory.join("a.mp3"), mpeg).unwrap();
        fs::write(directory.join("b.flac"), b"fLaC\0\0\0\x22").unwrap();
        fs::write(directory.join("c.bin"), vec![0; 100000]).unwrap();
        fs::write(directory.join("d.vide"), []).unwrap();
        fs::write(directory.join("e.id3"), b"ID3\x03\0\0\x80\0\0\0").unwrap();
        directory
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Résoudre et vérifier la cible avant le nettoyage récursif du dossier de test.
        let root = self.0.canonicalize().unwrap();
        let temp = std::env::temp_dir().canonicalize().unwrap();
        assert!(root.starts_with(&temp));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rustmusic-parallel-test-")
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn compares_real_files_in_all_modes_and_records_existing_errors() {
    let fixture = Fixture::new();
    let corpus = fixture.corpus();
    let report_path = run(&corpus, &fixture.0.join("logs")).unwrap();
    let report = fs::read_to_string(report_path).unwrap();
    assert!(report.contains("Fichiers : 5"));
    assert!(report.contains("zéro régression observée"));
    assert!(report.contains("Résultats différents depuis la référence séquentielle : 0"));
    assert!(report.contains("Accès différents depuis la référence séquentielle : 0"));
    assert!(report.contains("Erreur(UnexpectedEof) : 1"));
    assert!(report.contains("Erreur(InvalidData) : 1"));
    assert!(report.contains("codec: Mp3"));
    assert!(report.contains("codec: Flac"));
    assert!(report.contains("1 simultané(s)"));
    assert!(report.contains("2 simultané(s)"));
    assert!(report.contains("4 simultané(s)"));
}

#[test]
fn audit_rejects_changed_results_accesses_and_missing_files() {
    let fixture = Fixture::new();
    let path = fixture.0.join("test.flac");
    fs::write(&path, b"fLaC\0\0\0\x22").unwrap();
    let paths = [path];
    let reference = measure_scan(&paths, 1, "Référence test").unwrap();
    for mutation in 0..7 {
        let mut current = measure_scan(&paths, 4, "Test").unwrap();
        let result = &mut current.results[0];
        match mutation {
            0 => {
                result.result = Ok(AudioAnalysis {
                    format: AudioFormatResult::Candidate(AudioFileFormat::Flac),
                    codec: AudioCodec::Flac,
                })
            }
            1 => {
                result.result = Ok(AudioAnalysis {
                    format: AudioFormatResult::Detected(AudioFileFormat::Flac),
                    codec: AudioCodec::Mp3,
                })
            }
            2 => result.result = Err(io::Error::new(io::ErrorKind::Other, "nouvelle erreur")),
            3 => result.accesses.bytes += 1,
            4 => result.accesses.reads += 1,
            5 => result.accesses.seeks += 1,
            _ => result.accesses.positions += 1,
        }
        let mut audit = Audit::default();
        audit.check(&paths, "Test", &reference, &current);
        assert!(!audit.passed());
        assert_eq!(audit.files.len(), 1);
    }
    let mut audit = Audit::default();
    audit.check(
        &paths,
        "Manquant",
        &reference,
        &Scan {
            wall: Duration::ZERO,
            results: Vec::new(),
        },
    );
    assert_eq!(audit.incomplete, 1);
    assert!(!audit.passed());
}

#[test]
fn reports_speed_from_wall_time_even_when_cumulative_file_time_increases() {
    let metrics = [(100, 100), (60, 120), (40, 160)].map(|(wall, cumulative)| {
        vec![
            Metrics {
                wall: Duration::from_secs(wall),
                cumulative: Duration::from_secs(cumulative),
                accesses: Accesses::default()
            };
            6
        ]
    });
    let mut output = Vec::new();
    write_summary(&mut output, &metrics, &Audit::default(), 120).unwrap();
    let report = String::from_utf8(output).unwrap();
    assert!(report.contains("2 fichier(s) simultané(s) : 60s"));
    assert!(report.contains("gain +40.00 %"));
    assert!(report.contains("4 fichier(s) simultané(s) : 40s"));
    assert!(report.contains("gain +60.00 %"));
    assert!(report.contains("médiane 160s"));
}

#[test]
fn balances_the_order_of_all_three_modes() {
    let mut positions = [[0; 3]; 3];
    let mut unique = BTreeSet::new();
    for order in ORDERS {
        assert_eq!(
            order.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([0, 1, 2])
        );
        assert!(unique.insert(order));
        for (position, mode) in order.into_iter().enumerate() {
            positions[mode][position] += 1;
        }
    }
    assert_eq!(positions, [[2; 3]; 3]);
}
