//! Décodeurs WMA de karbon-audio-lgpl sur de vrais fichiers ASF : ces tests ont besoin du
//! lecteur de conteneur, qui est ici.
use super::wma_decoder::{WmaDecoder, wma_stream};
use crate::decoder::{AudioDecoder, DecoderOptions};
use crate::source::format::asf::AsfReader;
use karbon_audio_lgpl::wma::{WmaStream, make_wma_decoder};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Paquets (`block_align` au plus) des objets d'un fichier, comme `WmaDecoder` les transmet.
fn file_packets(path: &Path, format_tag: Option<u16>) -> Option<(WmaStream, Vec<Vec<u8>>)> {
    let mut reader = AsfReader::open(Box::new(File::open(path).ok()?)).ok()?;
    let stream = wma_stream(&reader.header().audio);
    if format_tag.is_some_and(|tag| tag != stream.format_tag) {
        return None;
    }
    let mut packets = Vec::new();
    while let Some(object) = reader.next_object().unwrap() {
        packets.extend(object.data.chunks(usize::from(stream.block_align)).map(<[u8]>::to_vec));
    }
    Some((stream, packets))
}

fn files_in(variable: &str) -> Vec<PathBuf> {
    let Ok(dir) = std::env::var(variable) else {
        return Vec::new();
    };
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

/// Fichiers réels abîmés (bits inversés, troncatures) : `WMA_LOSSLESS_DIR=<dossier>`.
#[test]
#[ignore]
fn fuzz_real_lossless_files() {
    let mut seed: u64 = 42;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    for path in files_in("WMA_LOSSLESS_DIR") {
        let original = std::fs::read(&path).unwrap();
        for round in 0..40 {
            let mut data = original.clone();
            let flips = 1 + next() % 200;
            for _ in 0..flips {
                let at = 6000 + next() % (data.len().saturating_sub(6000).max(1));
                if at < data.len() {
                    data[at] ^= 1 << (next() % 8);
                }
            }
            if round % 5 == 0 {
                data.truncate(6000 + next() % data.len().max(1));
            }
            let Ok(mut decoder) = WmaDecoder::from_source(Box::new(std::io::Cursor::new(data)), DecoderOptions::default())
            else {
                continue;
            };
            let mut guard = 0;
            while let Ok(Some(_)) = decoder.next_block() {
                guard += 1;
                assert!(guard < 1_000_000);
            }
        }
        println!("{} : ok", path.display());
    }
}

/// Fichiers réels (`WMA_LOSSLESS_DIR=<dossier>`) : comptes égaux par paquet, et vitesses.
#[test]
#[ignore]
fn lossless_counting_matches_decoding_on_real_files() {
    for path in files_in("WMA_LOSSLESS_DIR") {
        let Some((stream, packets)) = file_packets(&path, Some(0x0163)) else { continue };
        let mut decoder = make_wma_decoder(&stream).unwrap();
        let mut counter = make_wma_decoder(&stream).unwrap();
        let mut decoded = Vec::new();
        let start = Instant::now();
        for packet in packets.iter().map(Vec::as_slice).chain([&[][..]]) {
            decoded.push(decoder.decode(packet).unwrap().frames as u64);
        }
        let decode_time = start.elapsed();
        let start = Instant::now();
        let counted: Vec<u64> = packets
            .iter()
            .map(Vec::as_slice)
            .chain([&[][..]])
            .map(|packet| counter.count_packet(packet).unwrap())
            .collect();
        let count_time = start.elapsed();
        assert_eq!(counted, decoded, "{}", path.display());
        println!(
            "{} : {} paquets, {} échantillons, décodage {decode_time:?}, comptage {count_time:?}",
            path.display(),
            packets.len(),
            decoded.iter().sum::<u64>()
        );
    }
}

/// Après `reset` au paquet k, sortie de chaque paquet comparée à celle du décodage continu.
#[test]
#[ignore]
fn lossless_output_after_reset_versus_continuous() {
    for path in files_in("WMA_LOSSLESS_DIR") {
        let Some((stream, packets)) = file_packets(&path, Some(0x0163)) else { continue };
        let mut decoder = make_wma_decoder(&stream).unwrap();
        let continuous: Vec<Vec<i32>> = packets
            .iter()
            .map(|packet| decoder.decode(packet).unwrap().int_plane(0).unwrap().to_vec())
            .collect();
        let mut tally = std::collections::BTreeMap::new();
        for k in 0..packets.len() {
            let mut decoder = make_wma_decoder(&stream).unwrap();
            if k > 0 {
                decoder.decode(&packets[k - 1]).unwrap();
            }
            decoder.reset();
            for index in k..(k + 8).min(packets.len()) {
                let block = decoder.decode(&packets[index]).unwrap();
                let out = block.int_plane(0).unwrap();
                let reference = &continuous[index];
                let kind = if out.is_empty() {
                    "vide"
                } else if out == &reference[..] {
                    "identique"
                } else if reference.starts_with(out) {
                    "préfixe"
                } else if reference.ends_with(out) {
                    "suffixe"
                } else {
                    "autre"
                };
                *tally.entry(kind).or_insert(0) += 1;
            }
        }
        println!("{} : {tally:?}", path.display());
    }
}

fn noise(seed: &mut u64) -> u8 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    (*seed >> 56) as u8
}

/// WMA Pro, paquets réels (corpus public, s'il est téléchargé) : les trames annoncées par les
/// champs de longueur (première trame non rendue déjà retirée) sont celles que le décodage
/// continu rend, à la découpe de fin près (moins d'une trame) ; puis des paquets altérés
/// octet par octet ne font pas paniquer.
#[test]
fn pro_real_packets_count_and_never_panic() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files/mutagen/tests/data/silence-2.wma");
    let Some((stream, packets)) = file_packets(&path, Some(0x0162)) else {
        return;
    };
    let size = usize::from(stream.block_align);
    let packets: Vec<Vec<u8>> = packets.into_iter().filter(|packet| packet.len() == size).collect();
    assert!(!packets.is_empty());
    let mut decoder = make_wma_decoder(&stream).unwrap();
    let mut counter = make_wma_decoder(&stream).unwrap();
    let (mut announced, mut decoded) = (0, 0);
    for packet in packets.iter().map(Vec::as_slice).chain([&[][..]]) {
        decoded += decoder.decode(packet).unwrap().frames as u64;
        announced += counter.count_packet(packet).unwrap();
    }
    assert!(decoded > 0 && decoded <= announced && announced < decoded + decoder.frame_len(), "{announced} / {decoded}");
    let mut seed = 0x0BAD_5EED_u64;
    for round in 0..20 {
        let mut decoder = make_wma_decoder(&stream).unwrap();
        for packet in &packets {
            let mut packet = packet.clone();
            for _ in 0..1 + round % 4 {
                let at = usize::from(noise(&mut seed)) * usize::from(noise(&mut seed)) % size;
                packet[at] ^= 1 << (noise(&mut seed) % 8);
            }
            let _ = decoder.decode(&packet);
        }
        let _ = decoder.decode(&[]);
    }
}

/// WMA Voice, fichiers réels (`WMA_VOICE_DIR`) : décodage complet, puis paquets altérés sans
/// panique, et mesure de vitesse (meilleur de 10 passes).
#[test]
#[ignore = "Définir WMA_VOICE_DIR (fichiers wmavoice_*.wma)"]
fn voice_real_files_decode_and_survive_corruption() {
    for path in files_in("WMA_VOICE_DIR") {
        let Some((stream, packets)) = file_packets(&path, None) else { continue };
        let mut best = f64::MAX;
        let mut total = 0;
        for _ in 0..10 {
            let mut decoder = make_wma_decoder(&stream).unwrap();
            let started = Instant::now();
            total = 0;
            for packet in &packets {
                total += decoder.decode(packet).map_or(0, |block| block.frames);
            }
            total += decoder.decode(&[]).map_or(0, |block| block.frames);
            best = best.min(started.elapsed().as_secs_f64());
        }
        println!("{} : {total} échantillons, {:.2} ms", path.display(), best * 1000.0);
        let mut decoder = make_wma_decoder(&stream).unwrap();
        let mut state = 99u32;
        for packet in &packets {
            let mut damaged = packet.clone();
            for _ in 0..3 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let bit = (state >> 8) as usize % (damaged.len() * 8);
                damaged[bit / 8] ^= 1 << (bit % 8);
            }
            let _ = decoder.decode(&damaged);
        }
        let _ = decoder.decode(&[]);
    }
}
