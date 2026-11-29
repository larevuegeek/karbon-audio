use super::*;
use crate::decoder::{AudioDecoder, AudioPlanes, DecoderOptions};
use crate::source::format::asf::asf_test_file::{TestLayout, TestStream, build_asf};
use std::fs;
use std::io::Cursor;

/// Flux WMA v2 mono à 22 050 Hz (trames de 1024) avec réservoir de bits.
fn silent_stream() -> TestStream {
    TestStream {
        channels: 1,
        sample_rate: 22_050,
        bytes_per_second: 2_000,
        extra: vec![0, 0, 0, 0, 2, 0, 0, 0, 0, 0],
        ..TestStream::wma_v2(64)
    }
}

/// Super-trames de silence : compteur de trames, puis des zéros (une trame = un bit à 0,
/// canal non codé). Une super-trame sans réserve perd sa première trame (à cheval).
fn silent_file(counts: &[u8], layout: &TestLayout) -> Vec<u8> {
    let stream = silent_stream();
    let packets: Vec<Vec<u8>> = counts
        .iter()
        .enumerate()
        .map(|(index, &count)| {
            let mut packet = vec![0u8; 64];
            packet[0] = ((index as u8 & 15) << 4) | count;
            packet
        })
        .collect();
    // Deux paquets WMA par objet média, puis un objet d'un seul paquet.
    let mut objects: Vec<Vec<u8>> = packets.chunks(2).map(|pair| pair.concat()).collect();
    if let Some(last) = objects.pop() {
        objects.extend(last.chunks(64).map(<[u8]>::to_vec));
    }
    build_asf(&stream, &objects, layout)
}

fn open_bytes(file: Vec<u8>) -> WmaDecoder {
    WmaDecoder::from_source(Box::new(Cursor::new(file)), DecoderOptions::default()).unwrap()
}

#[test]
fn counts_frames_like_the_reference_and_trims_the_delay() {
    let counts = [3, 2, 4, 1, 5, 2, 3, 6, 1, 2, 2, 4];
    for layout in [TestLayout::default(), TestLayout { multiple_payloads: true, packet_size: 200, ..TestLayout::default() }] {
        let mut decoder = open_bytes(silent_file(&counts, &layout));
        assert_eq!(decoder.spec().sample_rate, 22_050);
        // Trames : somme des compteurs - 1 (début), + 1 (fin de flux), - 2 (retard).
        let expected = (counts.iter().map(|&count| u64::from(count)).sum::<u64>() - 2) * 1024;
        let output = decode_all(&mut decoder, usize::MAX);
        assert_eq!(output.len() as u64, expected);
        assert!(output.iter().all(|&value| value == 0.0));
        // L'indexation du premier déplacement rend la durée exacte.
        assert_eq!(decoder.seek(0).unwrap(), 0);
        assert_eq!(decoder.total_frames(), Some(expected));
        for target in [0, 1, 1023, 1024, 5000, expected / 2, expected - 1, expected, expected + 10] {
            let landed = decoder.seek(target).unwrap();
            assert_eq!(landed, target.min(expected));
            let rest = decode_all(&mut decoder, usize::MAX);
            assert_eq!(rest.len() as u64, expected - landed, "cible {target}");
        }
    }
}

#[test]
fn ignores_corrupted_packets_without_panicking() {
    let file = silent_file(&[3, 2, 4, 1, 5, 2, 3, 6], &TestLayout::default());
    let mut state = 99u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    for _ in 0..500 {
        let mut corrupted = file.clone();
        // En-tête intact (les octets de données seulement), contenu aléatoire.
        for _ in 0..1 + next() % 40 {
            let position = 600 + next() % (corrupted.len() - 600);
            corrupted[position] = next() as u8;
        }
        if let Ok(mut decoder) = WmaDecoder::from_source(Box::new(Cursor::new(corrupted)), DecoderOptions::default()) {
            let _ = decode_all(&mut decoder, 1 << 20);
            let _ = decoder.seek(3000);
            let _ = decode_all(&mut decoder, 1 << 20);
        }
    }
}

/// Décodage complet, entrelacé en f64 (entiers ramenés à ±1).
fn decode_all(decoder: &mut WmaDecoder, limit: usize) -> Vec<f64> {
    let channels = usize::from(decoder.spec().channels);
    let mut samples = Vec::new();
    while samples.len() < limit * channels {
        let Some(block) = decoder.next_block().unwrap() else { break };
        for frame in 0..block.frames {
            for channel in 0..channels {
                samples.push(match block.planes {
                    AudioPlanes::Float(planes) => f64::from(planes[channel][frame]),
                    AudioPlanes::Int(planes) => f64::from(planes[channel][frame]) / 8_388_608.0,
                    AudioPlanes::Dsd(_) => unreachable!(),
                });
            }
        }
    }
    samples.truncate(limit * channels);
    samples
}

fn snr(reference: &[f64], actual: &[f64]) -> f64 {
    let signal: f64 = reference.iter().map(|value| value * value).sum();
    let error: f64 = reference.iter().zip(actual).map(|(a, b)| (a - b) * (a - b)).sum();
    if error == 0.0 { f64::INFINITY } else { 10.0 * (signal / error.max(1e-300)).log10() }
}

/// Déplacements sur de vrais fichiers (`WMA_SEEK_DIR`) : la sortie après `seek` doit coïncider
/// avec le décodage linéaire à la même position (au bruit de substitution près en v1/v2 :
/// 15 dB au moins, quand un décalage d'une trame donne quelques dB).
#[test]
#[ignore = "WMA_SEEK_DIR=<dossier de fichiers .wma>"]
fn seeks_match_linear_decoding_on_real_files() {
    let directory = std::env::var("WMA_SEEK_DIR").unwrap();
    let mut failures = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let Ok(mut decoder) = WmaDecoder::open(&path, DecoderOptions::default()) else { continue };
        let channels = usize::from(decoder.spec().channels);
        let linear = decode_all(&mut decoder, usize::MAX);
        let length = (linear.len() / channels) as u64;
        let errors = decoder.decode_errors();
        let estimate = decoder.total_frames();
        decoder.seek(0).unwrap();
        let exact = decoder.total_frames();
        let again = decode_all(&mut decoder, usize::MAX);
        let mut worst = snr(&linear, &again);
        // Les découpes de fin WMA Pro ne sont pas comptées : moins d'une trame d'écart.
        let frame = 8192;
        if again.len() != linear.len() || exact.is_some_and(|exact| exact.abs_diff(length) >= frame) {
            failures.push(format!("{} : longueur {} / {} total {exact:?}", path.display(), again.len(), linear.len()));
        }
        for step in 1..8u64 {
            let target = length * step / 8 + step * 37;
            if target >= length { continue }
            let landed = decoder.seek(target).unwrap();
            assert_eq!(landed, target);
            let window = 4096usize.min((length - target) as usize);
            let actual = decode_all(&mut decoder, window);
            let start = target as usize * channels;
            let reference = &linear[start..start + window * channels];
            let value = snr(reference, &actual);
            // Quasi-silence faite du seul bruit de substitution : l'index du générateur de
            // bruit dépend de tout le passé et diffère après un déplacement.
            let energy: f64 = reference.iter().map(|value| value * value).sum();
            let value = if energy < 1e-6 { f64::INFINITY } else { value };
            worst = worst.min(value);
            if actual.len() != reference.len() || value < 15.0 {
                failures.push(format!("{} : cible {target} SNR {value:.1} dB", path.display()));
            }
        }
        println!("{} : {length} échantillons (estimé {estimate:?}, exact {exact:?}), pire SNR après seek {worst:.1} dB, {errors} paquets en erreur", path.display());
    }
    assert!(failures.is_empty(), "{failures:#?}");
}


/// Vitesse de décodage (`WMA_BENCH_DIR`) : meilleur de cinq passes, fichier en mémoire.
#[test]
#[ignore = "WMA_BENCH_DIR=<dossier de fichiers .wma>"]
fn decoding_speed_on_real_files() {
    let directory = std::env::var("WMA_BENCH_DIR").unwrap();
    let (mut audio, mut spent) = (0.0, 0.0);
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let data = fs::read(&path).unwrap();
        let mut best = f64::MAX;
        let mut seconds = 0.0;
        for _ in 0..5 {
            let source = Box::new(std::io::Cursor::new(data.clone()));
            let Ok(mut decoder) = WmaDecoder::from_source(source, DecoderOptions::default()) else { break };
            let started = std::time::Instant::now();
            let mut frames = 0;
            while let Some(block) = decoder.next_block().unwrap() {
                frames += block.frames;
            }
            best = best.min(started.elapsed().as_secs_f64());
            seconds = frames as f64 / f64::from(decoder.spec().sample_rate);
        }
        if best < f64::MAX {
            audio += seconds;
            spent += best;
        }
    }
    println!("{audio:.1} s d'audio en {:.1} ms : {:.0}× temps réel", spent * 1000.0, audio / spent);
}

/// Fichiers réels abîmés (`WMA_FUZZ_DIR`) : octets modifiés et coupures, en-tête compris ;
/// ni panique ni boucle sans fin, déplacements compris.
#[test]
#[ignore = "WMA_FUZZ_DIR=<dossier de fichiers .wma>"]
fn survives_corrupted_real_files() {
    let directory = std::env::var("WMA_FUZZ_DIR").unwrap();
    let mut state = 2024u64;
    let mut next = move || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    for entry in fs::read_dir(directory).unwrap() {
        let data = fs::read(entry.unwrap().path()).unwrap();
        // Fichiers de taille raisonnable seulement (temps de test).
        let data = &data[..data.len().min(400_000)];
        for round in 0..60 {
            let mut corrupted = data.to_vec();
            let flips = if round % 3 == 0 { 1 } else { 1 + next() % 64 };
            for _ in 0..flips {
                let position = if round % 5 == 0 { next() % 600.min(corrupted.len()) } else { next() % corrupted.len() };
                corrupted[position] ^= 1 << (next() % 8);
            }
            corrupted.truncate(corrupted.len() - next() % (corrupted.len() / 4 + 1));
            let _ = crate::source::format::asf::read_asf_codec(&mut Cursor::new(&corrupted), 0);
            let Ok(mut decoder) = WmaDecoder::from_source(Box::new(Cursor::new(corrupted)), DecoderOptions::default()) else { continue };
            let _ = decode_all(&mut decoder, 1 << 21);
            if round % 4 == 0 {
                let _ = decoder.seek(10_000);
                let _ = decode_all(&mut decoder, 1 << 18);
            }
        }
    }
}
