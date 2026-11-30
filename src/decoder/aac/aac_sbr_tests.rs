//! HE-AAC de bout en bout : échantillons de conformité (FATE, ISO/IEC 14496-26) placés sous
//! `tests/audio-corpus/files/heaac` par `tests/audio-corpus/fetch-heaac.ps1`. Les tests qui en
//! dépendent sont sans effet si les fichiers manquent ; les autres sont synthétiques.

use super::*;
use crate::decoder::aac::{AacDecoder, RawAacDecoder};
use crate::decoder::{AudioDecoder, AudioSpec, DecoderOptions, PacketDecoder, open_audio_decoder};
use crate::source::format::mpeg4::{Mpeg4Codec, Mpeg4Reader};
use std::io::Cursor;
use std::path::PathBuf;

fn sample(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files/heaac").join(name);
    path.exists().then_some(path)
}

/// Décodage complet : spécification et plans.
fn decode(decoder: &mut dyn AudioDecoder) -> (AudioSpec, Vec<Vec<f32>>) {
    let spec = decoder.spec();
    let mut planes = vec![Vec::new(); usize::from(spec.channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    (spec, planes)
}

fn snr(reference: impl Iterator<Item = f64>, test: impl Iterator<Item = f64>) -> f64 {
    let (mut signal, mut error) = (0.0, 0.0);
    for (a, b) in reference.zip(test) {
        signal += a * a;
        error += (a - b) * (a - b);
    }
    if error == 0.0 { f64::INFINITY } else { 10.0 * (signal / error).log10() }
}

/// Sorties de référence 16 bits des flux de conformité (ordre des canaux de la norme).
#[test]
fn matches_conformance_references() {
    // (flux, référence, plan de sortie de chaque canal de la référence)
    let cases: [(&str, &str, &[usize]); 5] = [
        ("al_sbr_cm_48_2.mp4", "al_sbr_hq_cm_48_2.s16", &[0, 1]),
        // 5.1 décrit par un PCE : référence C, Ls, Rs, LFE, L, R ; sortie L, R, C, LFE, Ls, Rs.
        ("al_sbr_cm_48_5.1.mp4", "al_sbr_hq_cm_48_5.1.s16", &[2, 4, 5, 3, 0, 1]),
        ("al_sbr_ps_04_new.mp4", "al_sbr_ps_04_ur.s16", &[0, 1]),
        ("al_sbr_ps_06_new.mp4", "al_sbr_ps_06_ur.s16", &[0, 1]),
        ("al_sbr_sr_48_2_fsaac48.mp4", "al_sbr_hq_sr_48_2_fsaac48.s16", &[0, 1]),
    ];
    for (stream, reference, order) in cases {
        let (Some(stream_path), Some(reference_path)) = (sample(stream), sample(reference)) else {
            continue;
        };
        let reference: Vec<f64> = std::fs::read(reference_path)
            .unwrap()
            .chunks_exact(2)
            .map(|pair| f64::from(i16::from_le_bytes([pair[0], pair[1]])) / 32768.0)
            .collect();
        let mut decoder = open_audio_decoder(&stream_path, DecoderOptions::default()).unwrap();
        let (spec, planes) = decode(decoder.as_mut());
        assert_eq!(usize::from(spec.channels), order.len(), "{stream}");
        let frames = planes[0].len();
        assert_eq!(frames * order.len(), reference.len(), "{stream}");
        let ours = (0..frames).flat_map(|n| order.iter().map(move |&plane| (plane, n))).map(|(plane, n)| f64::from(planes[plane][n]));
        let quality = snr(reference.iter().copied(), ours);
        // Sans la feature `aac-ps34`, les flux PS à 34 bandes ou avec IPD/OPD sont rendus par
        // le PS de base (paramètres ramenés à 20 bandes, phases ignorées) : stéréo approchée,
        // loin de la référence.
        let extended = ["al_sbr_ps_04_new.mp4", "al_sbr_ps_06_new.mp4"].contains(&stream);
        let minimum = if cfg!(feature = "aac-ps34") || !extended { 70.0 } else { 10.0 };
        assert!(quality > minimum, "{stream} : {quality:.1} dB");
    }
}

/// Signalisations : hiérarchique (type 5/29), compatible (0x2B7/0x548), implicite et SBR
/// sous-échantillonné ; fréquence, canaux et durée de sortie.
#[test]
fn applies_every_signalling_mode() {
    // (flux, fréquence, canaux, échantillons attendus)
    let cases = [
        ("al_sbr_cm_48_2.mp4", 48000, 2, 1_544_192),
        ("al_sbr_sig_48_2_sig0.mp4", 48000, 2, 1_179_648),
        ("al_sbr_i_48_1.mp4", 48000, 2, 819_200),
        ("al_sbr_ps_04_new.mp4", 32000, 2, 217_088),
        ("al_sbr_sr_48_2_fsaac48.mp4", 48000, 2, 1_175_552),
        ("al960_sbr_ps_00.mp4", 32000, 2, 0),
    ];
    for (stream, rate, channels, frames) in cases {
        let Some(path) = sample(stream) else { continue };
        let mut decoder = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
        let (spec, planes) = decode(decoder.as_mut());
        assert_eq!((spec.sample_rate, spec.channels), (rate, channels), "{stream}");
        if frames > 0 {
            assert_eq!(planes[0].len(), frames, "{stream}");
        }
        assert!(planes.iter().all(|plane| plane.iter().all(|value| value.is_finite())), "{stream}");
    }
}

/// Paquets bruts et AudioSpecificConfig d'un fichier MPEG-4.
fn packets(path: &PathBuf) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut reader = Mpeg4Reader::open(Box::new(std::fs::File::open(path).unwrap())).unwrap();
    let Mpeg4Codec::Aac { audio_specific_config } = reader.track().codec.clone() else { panic!("piste AAC attendue") };
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push(packet.data.to_vec());
    }
    (audio_specific_config, packets)
}

/// Flux ADTS (profil LC, fréquence du cœur) bâti sur les paquets d'un fichier MPEG-4.
fn adts(core_index: u8, channels: u8, packets: &[Vec<u8>]) -> Vec<u8> {
    let mut stream = Vec::new();
    for packet in packets {
        let length = packet.len() + 7;
        stream.extend_from_slice(&[
            0xFF,
            0xF1,
            (1 << 6) | (core_index << 2) | (channels >> 2),
            ((channels & 3) << 6) | (length >> 11) as u8,
            (length >> 3) as u8,
            ((length as u8 & 7) << 5) | 0x1F,
            0xFC,
        ]);
        stream.extend_from_slice(packet);
    }
    stream
}

/// ADTS n'annonce que le cœur LC : le SBR (et le PS d'un flux mono) est détecté sur la
/// première trame, et le rendu est celui du même flux en MPEG-4.
#[test]
fn detects_implicit_sbr_in_adts() {
    for (stream, core_index, channels) in [("al_sbr_cm_48_2.mp4", 6u8, 2u8), ("al_sbr_i_48_1.mp4", 6, 1)] {
        let Some(path) = sample(stream) else { continue };
        let (_, packets) = packets(&path);
        let mut raw = RawAacDecoder::from_source(Box::new(Cursor::new(adts(core_index, channels, &packets)))).unwrap();
        assert_eq!(raw.total_frames(), Some(packets.len() as u64 * 2048));
        let (spec, ours) = decode(&mut raw);
        assert_eq!((spec.sample_rate, spec.channels), (48000, 2), "{stream}");
        let mut mp4 = open_audio_decoder(&path, DecoderOptions { gapless: false }).unwrap();
        let (_, theirs) = decode(mp4.as_mut());
        assert_eq!(ours, theirs, "{stream}");
    }
}

/// Déplacements : position exacte toujours ; retour au début identique au décodage linéaire ;
/// ailleurs, la bande haute reprend au premier en-tête SBR suivant (point d'accès) : passé
/// celui-ci, même énergie par trame à 1,5 dB près au-dessus de -60 dB (l'indice du bruit SBR,
/// propre à toute l'histoire du flux, diffère).
#[test]
fn seeks_he_aac_to_the_exact_sample() {
    for stream in ["al_sbr_cm_48_2.mp4", "al_sbr_ps_06_new.mp4", "al_sbr_i_48_1.mp4"] {
        let Some(path) = sample(stream) else { continue };
        let mut decoder = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
        let (_, linear) = decode(decoder.as_mut());
        let total = linear[0].len() as u64;
        for target in [0, 1, 2047, 2048, 100_000, total / 2 + 777, total - 30_000, total] {
            assert_eq!(decoder.seek(target).unwrap(), target);
            let (_, after) = decode(decoder.as_mut());
            assert_eq!(after[0].len() as u64, total - target, "{stream} {target}");
            let start = target as usize;
            if target < 2048 {
                for (plane, ours) in linear.iter().zip(&after) {
                    assert_eq!(&plane[start..], &ours[..], "{stream} {target}");
                }
                continue;
            }
            // Plancher à -60 dB par échantillon : silences et plancher du SBR (≈ -72 dB) confondus.
            let energy = |values: &[f32]| values.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() + 2048e-6;
            let frames = after[0].len() / 2048;
            let converged = (0..frames).find(|&first| {
                (first..frames).all(|frame| {
                    linear.iter().zip(&after).all(|(plane, ours)| {
                        let range = frame * 2048..(frame + 1) * 2048;
                        let ratio = energy(&ours[range.clone()]) / energy(&plane[start + range.start..start + range.end]);
                        (10.0 * ratio.log10()).abs() < 1.5
                    })
                })
            });
            assert!(frames == 0 || converged.is_some_and(|frame| frame <= 24), "{stream} {target} : {converged:?}");
        }
    }
}

/// Paquets HE-AAC tronqués ou altérés : erreur ou trame complète, jamais de panique.
#[test]
fn survives_corrupted_he_aac_packets() {
    for stream in ["al_sbr_cm_48_2.mp4", "al_sbr_ps_06_new.mp4", "al960_sbr_ps_00.mp4"] {
        let Some(path) = sample(stream) else { continue };
        let (config, packets) = packets(&path);
        let mut decoder = AacDecoder::new(&config).unwrap();
        let frames = decoder.frame_length();
        let mut state = 0x2545_F491u32;
        for (index, packet) in packets.iter().enumerate().take(200) {
            let mut damaged = packet.clone();
            for _ in 0..1 + index % 4 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let bit = state as usize % (damaged.len() * 8).max(1);
                if let Some(byte) = damaged.get_mut(bit / 8) {
                    *byte ^= 0x80 >> (bit % 8);
                }
            }
            damaged.truncate(damaged.len() - index % 3 * damaged.len() / 4);
            for candidate in [&damaged, packet] {
                if let Ok(block) = decoder.decode(candidate) {
                    assert_eq!(block.frames, frames);
                    assert!((0..usize::from(block.spec.channels)).all(|c| block.float_plane(c).unwrap().iter().all(|v| v.is_finite())));
                }
            }
        }
    }
}

/// Paquets aléatoires pour des configurations HE-AAC (stéréo SBR, mono SBR + PS à 960,
/// SBR sous-échantillonné) : erreur ou trame complète, jamais de panique.
#[test]
fn never_panics_on_random_he_aac_packets() {
    // Type 5 stéréo 22,05 → 44,1 kHz ; type 29 mono 24 → 48 kHz, trame de 960 ; LC 48 kHz
    // avec extension 0x2B7 à 48 kHz (sous-échantillonné).
    let configs: [(&[u8], u32, u16, usize); 3] = [
        (&[0x2B, 0x92, 0x08, 0x00], 44100, 2, 2048),
        (&[0xEB, 0x09, 0x8A, 0x00], 48000, 2, 1920),
        (&[0x11, 0x90, 0x56, 0xE5, 0x98], 48000, 2, 1024),
    ];
    for (config, rate, channels, frames) in configs {
        let mut decoder = AacDecoder::new(config).unwrap();
        assert!(decoder.sbr_active());
        assert_eq!((decoder.spec().sample_rate, decoder.spec().channels, decoder.frame_length()), (rate, channels, frames));
        let frames = decoder.frame_length();
        let mut state = 0x0BAD_5EEDu32;
        for round in 0..3000 {
            let length = round % 400;
            let packet: Vec<u8> = (0..length)
                .map(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (state >> 16) as u8
                })
                .collect();
            if let Ok(block) = decoder.decode(&packet) {
                assert_eq!(block.frames, frames);
                for channel in 0..usize::from(block.spec.channels) {
                    assert!(block.float_plane(channel).unwrap().iter().all(|value| value.is_finite()));
                }
            }
        }
    }
}

/// Extensions SBR aléatoires derrière un élément : jamais de panique, sortie finie.
#[test]
fn survives_random_sbr_extensions() {
    let config = SbrConfig { rate: 44100, time_slots: 16, downsampled: false };
    let core = vec![0.25f32; 1024];
    let mut left = vec![0.0f32; 2048];
    let mut right = vec![0.0f32; 2048];
    let mut state = 0x9E37_79B9u32;
    for (kind, stereo) in [(SbrElementKind::Single, true), (SbrElementKind::Pair, false), (SbrElementKind::Lfe, false)] {
        let mut element = SbrElement::new(config, kind, stereo);
        for round in 0..3000 {
            let length = 1 + round % 64;
            let payload: Vec<u8> = (0..length)
                .map(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    // En-tête valide une fois sur deux : bs_header_flag puis paramètres.
                    (state >> 16) as u8
                })
                .collect();
            let reader = BitReader::new(&payload);
            element.read_extension(&reader, length, round % 7 == 0);
            element.render([&core, &core], [&mut left, &mut right]);
            assert!(left.iter().chain(&right).all(|value| value.is_finite()));
        }
    }
}

/// Signalisation implicite : un paquet LC portant une extension SBR fait passer le décodeur
/// en HE-AAC (fréquence double, mono rendu en stéréo) ; sans extension, rien ne change.
#[test]
fn detects_implicit_sbr_on_the_first_packet() {
    // LC 22 050 Hz mono, puis un SCE silencieux suivi d'un FIL d'extension SBR vide.
    let config = [0x13, 0x88];
    let mut packet = vec![0u8; 16];
    // SCE (0), tag 0, gain global 100, fenêtre longue, max_sfb 0, aucune section.
    let bits: [(u32, usize); 16] = [
        (0, 3), (0, 4), (100, 8), (0, 1), (0, 2), (0, 1), (0, 6), (0, 1), (0, 3),
        (6, 3), (2, 4), (13, 4), (0, 12), (7, 3), (0, 0), (0, 0),
    ];
    let mut position = 0;
    for (value, count) in bits {
        for bit in (0..count).rev() {
            if value >> bit & 1 != 0 {
                packet[position / 8] |= 0x80 >> (position % 8);
            }
            position += 1;
        }
    }
    packet.truncate(position.div_ceil(8));
    let mut decoder = AacDecoder::new(&config).unwrap();
    assert_eq!(decoder.spec().sample_rate, 22050);
    assert!(decoder.detect_implicit_sbr(&packet).unwrap());
    assert!(decoder.sbr_active());
    assert_eq!((decoder.spec().sample_rate, decoder.spec().channels, decoder.frame_length()), (44100, 2, 2048));
    let block = decoder.decode(&packet).unwrap();
    assert_eq!(block.frames, 2048);
    // Cœur seul : jamais de SBR.
    let mut core = AacDecoder::core_only(&config).unwrap();
    assert!(!core.detect_implicit_sbr(&packet).unwrap());
    // Paquet indécodable : erreur, la détection reste possible sur le suivant.
    let mut later = AacDecoder::new(&config).unwrap();
    assert!(later.detect_implicit_sbr(&[0x20]).is_err());
    assert!(later.detect_implicit_sbr(&packet).unwrap());
    assert_eq!((core.spec().sample_rate, core.spec().channels), (22050, 1));
}



/// Vitesse de décodage (paquets en mémoire, meilleur de 15 passes) des fichiers du dossier
/// `RUSTMUSIC_HEAAC_BENCH` : `cargo test --release bench_he_aac -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_he_aac() {
    let Some(directory) = std::env::var_os("RUSTMUSIC_HEAAC_BENCH") else { return };
    let mut paths: Vec<PathBuf> = std::fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    for path in paths {
        let (config, packets) = packets(&path);
        let mut decoder = AacDecoder::new(&config).unwrap();
        let rate = f64::from(decoder.spec().sample_rate);
        let mut best = f64::MAX;
        for _ in 0..15 {
            decoder.restart();
            let started = std::time::Instant::now();
            for packet in &packets {
                let _ = decoder.decode(packet);
            }
            best = best.min(started.elapsed().as_secs_f64());
        }
        let seconds = packets.len() as f64 * decoder.frame_length() as f64 / rate;
        eprintln!("{} : {:.1} ms pour {seconds:.1} s ({:.0}× temps réel)", path.display(), best * 1e3, seconds / best);
    }
}

/// Liste d'éditions d'une piste à l'horloge du cœur (24 kHz) rendue à 48 kHz : media_time
/// 2112 et durée 25317 sont des tics de 1/24000 s, soit 4224 et 50634 échantillons de sortie
/// (règle de FFmpeg depuis la correction de `mov_fix_index` ; FFmpeg 9.1 compte encore le
/// saut à l'horloge de la piste et commence 128 échantillons plus tôt).
#[test]
fn applies_edit_lists_at_the_output_rate() {
    let Some(path) = sample("sbr_edit_end.mp4") else { return };
    let mut raw = open_audio_decoder(&path, DecoderOptions { gapless: false }).unwrap();
    let (_, raw) = decode(raw.as_mut());
    let mut trimmed = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
    assert_eq!(trimmed.total_frames(), Some(50_634));
    let (spec, trimmed) = decode(trimmed.as_mut());
    assert_eq!((spec.sample_rate, spec.channels), (48000, 2));
    for (all, window) in raw.iter().zip(&trimmed) {
        assert_eq!(&all[4224..4224 + 50_634], &window[..]);
    }
}
