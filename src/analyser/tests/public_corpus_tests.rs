//! Corpus public téléchargé séparément, sans accès réseau pendant les tests Rust.
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::analyser::read_audio_analysis_from;

use crate::source::format::AudioFormatResult;

struct Counted {
    file: File,
    bytes: u64,
    reads: u64,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        let size = self.file.read(buffer)?;
        self.bytes += size as u64;
        Ok(size)
    }
}

impl Seek for Counted {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

fn run(conformance: bool) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let corpus = root.join("tests/audio-corpus");
    let manifest: Value = serde_json::from_slice(
        &fs::read(corpus.join("manifest.json")).expect("Manifeste du corpus absent"),
    )
    .unwrap();
    let mut records = Vec::new();
    let mut failures = Vec::new();
    for case in manifest["files"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let relative = case["local_path"].as_str().unwrap();
        assert!(!relative.contains("..") && relative.starts_with("files/"));
        let path = corpus.join(relative);
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(error) => {
                failures.push(format!("{id} : fichier absent/non lisible ({error}), lancer tests/audio-corpus/fetch.ps1"));
                continue;
            }
        };
        let hash: String = Sha256::digest(&data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if case["sha256"].as_str() != Some(&hash) {
            failures.push(format!("{id} : SHA-256 différent ou absent"));
            continue;
        }
        let mut source = Counted {
            file: File::open(path).unwrap(),
            bytes: 0,
            reads: 0,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            read_audio_analysis_from(&mut source)
        }));
        if source.bytes > 128 * 1024 {
            failures.push(format!("{id} : budget de 128 Kio de lecture dépassé"));
        }
        let actual = match result {
            Ok(Ok(analysis)) => {
                let (format, confidence) = match analysis.format {
                    AudioFormatResult::Detected(format) => (format!("{format:?}"), "Detected"),
                    AudioFormatResult::Candidate(format) => (format!("{format:?}"), "Candidate"),
                    AudioFormatResult::Unknown => ("Unknown".into(), "Unknown"),
                    AudioFormatResult::NeedMoreData { .. } => ("Unknown".into(), "NeedMoreData"),
                };
                json!({"format":format,"confidence":confidence,"codec":format!("{:?}",analysis.codec)})
            }
            Ok(Err(error)) => {
                json!({"error_kind":format!("{:?}",error.kind()),"error":error.to_string()})
            }
            Err(_) => {
                failures.push(format!("{id} : panique"));
                json!({"panic":true})
            }
        };
        if conformance {
            let expected = &case["expected"];
            if expected.is_null() {
                failures.push(format!("{id} : attente non examinée"));
            } else {
                let allowed_error = actual["error_kind"].as_str().is_some_and(|kind| {
                    expected["allowed_errors"].as_array().is_some_and(|kinds| {
                        kinds.iter().any(|allowed| allowed.as_str() == Some(kind))
                    })
                });
                if !allowed_error {
                    if expected["format"].is_null() && expected["allowed_errors"].is_array() {
                        failures.push(format!("{id} : rejet contrôlé attendu, obtenu {actual}"));
                    }
                    for field in ["format", "confidence", "codec"] {
                        if !expected[field].is_null() && actual[field] != expected[field] {
                            failures.push(format!(
                                "{id} : {field} attendu {}, obtenu {}",
                                expected[field], actual[field]
                            ));
                        }
                    }
                    if !actual["error_kind"].is_null() {
                        failures.push(format!("{id} : erreur inattendue {actual}"));
                    }
                }
            }
        }
        records.push(json!({"id":id,"actual":actual,"bytes_read":source.bytes,"read_calls":source.reads,"expected":case["expected"],"scope":case["scope"],"note":case["note"]}));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let log_dir = root.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join(format!(
        "audio-corpus-{}-{stamp}.log",
        if conformance {
            "conformance"
        } else {
            "inventory"
        }
    ));
    let gaps = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["scope"] == "coverage-gap")
        .count();
    fs::write(
        &log,
        serde_json::to_vec_pretty(
            &json!({"conformance":conformance,"files":records,"failures":failures,"coverage_gaps":gaps}),
        )
        .unwrap(),
    )
    .unwrap();
    println!(
        "Corpus public : {} fichiers examinés ; {} échecs ; {} lacunes explicites ; rapport {}",
        records.len(),
        failures.len(),
        gaps,
        log.display()
    );
    for failure in &failures {
        println!("{failure}");
    }
    assert!(
        failures.is_empty(),
        "Le corpus public contient des écarts, voir le rapport"
    );
}

#[test]
fn public_manifest_is_pinned_and_reviewed() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus");
    let manifest: Value =
        serde_json::from_slice(&fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let mut ids = std::collections::BTreeSet::new();
    for case in manifest["files"].as_array().unwrap() {
        assert!(ids.insert(case["id"].as_str().unwrap()));
        let hash = case["sha256"].as_str().unwrap();
        assert!(hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(!case["expected"].is_null());
        assert!(!case["evidence"].as_str().unwrap().is_empty());
        if case["scope"] == "coverage-gap" {
            assert!(case["desired_codec"].is_string());
        }
        if case["source"] != "fate" {
            let source = manifest["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|source| source["name"] == case["source"])
                .unwrap();
            let commit = source["commit"].as_str().unwrap();
            assert!(commit.len() == 40 && case["url"].as_str().unwrap().contains(commit));
        }
    }
}

#[test]
#[ignore = "Télécharger le corpus avec tests/audio-corpus/fetch.ps1 ; inventaire sans attentes"]
fn public_audio_corpus_inventory() {
    run(false);
}

#[test]
#[ignore = "Télécharger le corpus avec tests/audio-corpus/fetch.ps1 ; vérifie les attentes du manifeste"]
fn public_audio_corpus_conformance() {
    run(true);
}
