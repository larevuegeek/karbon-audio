//! Flux altérés : extension rejetée par son CRC et repli sur la couche inférieure, paquet
//! inutilisable masqué par du silence de même durée, sans perte de synchronisation.

use super::super::dts_lbr_test_streams::{LbrSpec, lbr_stream};
use super::super::dts_test_streams::{FRAME_SAMPLES, XllSpec, dts_hd_file};
use super::*;
use std::io::Cursor;

/// 5.1 à 48 kHz, 12 trames Core de 512 échantillons (voir `dts_decoder_tests`).
const FIXTURE: &[u8] = include_bytes!("dts_fixture_51.dts");
const CORE_SAMPLES: usize = 512;
const LBR_SAMPLES: usize = 4096;

fn open(bytes: Vec<u8>) -> DtsDecoder {
    DtsDecoder::from_source(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap()
}

/// Plans décodés, en flottants (sortie entière convertie telle quelle).
fn decode(decoder: &mut DtsDecoder) -> Vec<Vec<f64>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            match (block.float_plane(channel), block.int_plane(channel)) {
                (Some(samples), _) => plane.extend(samples.iter().map(|&v| f64::from(v))),
                (_, Some(samples)) => plane.extend(samples.iter().map(|&v| f64::from(v))),
                _ => unreachable!(),
            }
        }
    }
    planes
}

/// Positions des mots de synchronisation `sync`.
fn sync_positions(bytes: &[u8], sync: u32) -> Vec<usize> {
    (0..bytes.len().saturating_sub(3))
        .filter(|&at| {
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) == sync
        })
        .collect()
}

fn assert_silent(planes: &[Vec<f64>], range: std::ops::Range<usize>) {
    for (channel, plane) in planes.iter().enumerate() {
        assert!(
            plane[range.clone()].iter().all(|&value| value == 0.0),
            "canal {channel}, {range:?}"
        );
    }
}

fn assert_same(planes: &[Vec<f64>], reference: &[Vec<f64>], range: std::ops::Range<usize>) {
    for (channel, (plane, expected)) in planes.iter().zip(reference).enumerate() {
        assert_eq!(
            plane[range.clone()],
            expected[range.clone()],
            "canal {channel}"
        );
    }
}

#[test]
fn an_unreadable_core_frame_becomes_silence_of_the_same_length() {
    let reference = decode(&mut open(FIXTURE.to_vec()));
    let frames = sync_positions(FIXTURE, 0x7FFE_8001);
    assert_eq!(frames.len(), 12);
    let damaged = 5;
    let mut bytes = FIXTURE.to_vec();
    // PCHS (bits 109 à 111 de la trame, juste après l'en-tête) : nombre de canaux incohérent.
    bytes[frames[damaged] + 13] ^= 0x01;
    let mut decoder = open(bytes);
    let planes = decode(&mut decoder);
    assert_eq!(decoder.concealed, 1);
    assert_eq!(planes[0].len(), reference[0].len());
    assert_same(&planes, &reference, 0..damaged * CORE_SAMPLES);
    assert_silent(
        &planes,
        damaged * CORE_SAMPLES..(damaged + 1) * CORE_SAMPLES,
    );
    // La suite reprend (historique oublié) : du signal, de durée inchangée.
    let tail = &planes[0][(damaged + 2) * CORE_SAMPLES..];
    assert!(tail.iter().any(|&value| value.abs() > 0.01));
}

#[test]
fn a_destroyed_synchronization_word_keeps_the_timeline() {
    let reference = decode(&mut open(FIXTURE.to_vec()));
    let frames = sync_positions(FIXTURE, 0x7FFE_8001);
    let mut bytes = FIXTURE.to_vec();
    // Deux trames consécutives perdues (mots de synchronisation effacés).
    for damaged in [7, 8] {
        bytes[frames[damaged]..frames[damaged] + 4].fill(0);
    }
    let mut decoder = open(bytes);
    let planes = decode(&mut decoder);
    assert_eq!(decoder.concealed, 2);
    assert_eq!(planes[0].len(), reference[0].len());
    assert_same(&planes, &reference, 0..7 * CORE_SAMPLES);
    assert_silent(&planes, 7 * CORE_SAMPLES..9 * CORE_SAMPLES);
}

#[test]
fn a_lossless_frame_failing_its_header_crc_is_concealed_without_core() {
    let spec = XllSpec {
        bits: 24,
        fixed_order: [1, 2],
        decorrelation: 3,
        frames: 6,
    };
    let (bytes, signal) = dts_hd_file(&spec);
    let reference = decode(&mut open(bytes.clone()));
    assert_eq!(reference[0].len(), spec.frames * FRAME_SAMPLES);
    let xll = sync_positions(&bytes, 0x41A2_9547);
    assert_eq!(xll.len(), spec.frames);
    for (damaged, offset) in [(2, 14), (3, 16 + 10)] {
        // Octet de bourrage de l'en-tête commun, puis de l'en-tête d'ensemble : seuls les CRC
        // signalent l'altération.
        let mut corrupted = bytes.clone();
        corrupted[xll[damaged] + offset - 1] ^= 0x01;
        let mut decoder = open(corrupted);
        let planes = decode(&mut decoder);
        assert_eq!(decoder.concealed, 1, "trame {damaged}");
        assert_eq!(planes[0].len(), reference[0].len());
        let frame = damaged * FRAME_SAMPLES..(damaged + 1) * FRAME_SAMPLES;
        assert_silent(&planes, frame.clone());
        // Trames XLL indépendantes : les autres restent exactes.
        for channel in 0..2 {
            for (index, (&value, &expected)) in
                planes[channel].iter().zip(&signal[channel]).enumerate()
            {
                if !frame.contains(&index) {
                    assert_eq!(value, f64::from(expected), "canal {channel}, {index}");
                }
            }
        }
    }
}

#[test]
fn an_extension_substream_failing_its_crc_conceals_an_express_frame() {
    let spec = LbrSpec::stereo();
    let bytes = lbr_stream(&spec, 1);
    let reference = decode(&mut open(bytes.clone()));
    let substreams = sync_positions(&bytes, 0x6458_2025);
    let damaged = 3;
    let mut corrupted = bytes.clone();
    // nExtSSIndex et la taille d'en-tête sont couverts par le CRC ; l'octet 4 (bits libres de
    // l'utilisateur) ne l'est pas.
    corrupted[substreams[damaged] + 4] ^= 0xFF;
    let mut decoder = open(corrupted);
    assert_eq!(decode(&mut decoder), reference);
    assert_eq!(decoder.concealed, 0);
    // Code de l'horloge de référence (bit 68), lu mais inutilisé : seul le CRC le signale.
    let mut corrupted = bytes;
    corrupted[substreams[damaged] + 8] ^= 0x08;
    let mut decoder = open(corrupted);
    let planes = decode(&mut decoder);
    assert_eq!(decoder.concealed, 1);
    assert_eq!(planes[0].len(), reference[0].len());
    assert_same(&planes, &reference, 0..damaged * LBR_SAMPLES);
    assert_silent(&planes, damaged * LBR_SAMPLES..(damaged + 1) * LBR_SAMPLES);
}

#[test]
fn concealment_never_panics_and_keeps_regular_streams_whole() {
    let length = decode(&mut open(FIXTURE.to_vec()))[0].len();
    let frames = sync_positions(FIXTURE, 0x7FFE_8001);
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..200 {
        let mut bytes = FIXTURE.to_vec();
        // Bits inversés dans les données d'une à trois trames (en-tête de synchronisation
        // intact, après la première trame) : durée totale inchangée.
        for _ in 0..1 + random() % 3 {
            let frame = 1 + (random() % 10) as usize;
            let start = frames[frame] + 16;
            let at = start + (random() as usize) % (frames[frame + 1] - start);
            bytes[at] ^= 1 << (random() % 8);
        }
        let mut decoder = open(bytes);
        let planes = decode(&mut decoder);
        assert_eq!(planes[0].len(), length);
        assert!(planes.iter().flatten().all(|value| value.is_finite()));
        let _ = decoder.seek(random() % 6000);
        while let Ok(Some(_)) = decoder.next_block() {}
    }
}

/// Repli sur le Core d'un paquet dont la trame XLL est rejetée, sur les fichiers DTS-HD Master
/// Audio réels (Core et XLL) de `DTS_FUZZ_DIR` : le paquet altéré rend exactement la sortie
/// du Core en virgule fixe (celle d'un flux dont toutes les trames XLL sont rejetées), les
/// autres restent ceux du flux intact.
#[test]
#[ignore]
fn corrupted_lossless_frames_fall_back_to_the_core() {
    let Some(directory) = std::env::var_os("DTS_FUZZ_DIR") else {
        return;
    };
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let Ok(mut probe) = DtsDecoder::from_source(
            Box::new(Cursor::new(bytes.clone())),
            DecoderOptions::default(),
        ) else {
            continue;
        };
        let samples = probe.samples_per_frame as usize;
        // Trame XLL de chaque paquet d'un flux avec Core.
        let mut packets = Vec::new();
        while let Some(mark) = probe.stream.next_frame(false).unwrap() {
            let end = ((mark.offset + mark.length) as usize).min(bytes.len());
            let packet = &bytes[mark.offset as usize..end];
            let xll = (0..packet.len().saturating_sub(3))
                .find(|&at| packet[at..at + 4] == 0x41A2_9547u32.to_be_bytes());
            packets.push((mark.samples, xll.map(|at| mark.offset as usize + at)));
        }
        let complete = packets.len() >= 8
            && packets[..packets.len() - 1]
                .iter()
                .all(|&(core, xll)| core > 0 && xll.is_some());
        if !complete {
            eprintln!(
                "{} : ignoré (pas de Core et d'XLL dans chaque paquet)",
                path.display()
            );
            continue;
        }
        let corrupt = |data: &mut Vec<u8>, packet: usize| {
            let Some(at) = packets[packet].1 else {
                return;
            };
            // Taille de trame de l'en-tête commun : CRC faux.
            data[at + 7] ^= 0x10;
        };
        let reference = decode(&mut open(bytes.clone()));
        if reference[0].len() + samples < packets.len() * samples {
            eprintln!("{} : ignoré (paquets non rendus au début)", path.display());
            continue;
        }
        let mut fallback = bytes.clone();
        for packet in 0..packets.len() - 1 {
            corrupt(&mut fallback, packet);
        }
        let mut core_decoder = open(fallback);
        let mut core = decode(&mut core_decoder);
        // Toutes les trames XLL rejetées : flux rendu en 24 bits ; un flux XLL de 16 bits rend
        // le même Core décalé de 8 bits. Sans référence (Core seul rendu à une autre fréquence
        // ou sur d'autres haut-parleurs que l'XLL), seuls la durée et les autres paquets sont
        // vérifiés.
        let intact = open(bytes.clone());
        let bits = |decoder: &DtsDecoder| match decoder.spec().format {
            SampleFormat::Int { bits } => u32::from(bits),
            _ => 0,
        };
        let comparable = core_decoder.spec().sample_rate == intact.spec().sample_rate
            && core_decoder.spec().channels == intact.spec().channels;
        let shift = bits(&core_decoder).saturating_sub(bits(&intact));
        for value in core.iter_mut().flatten() {
            *value = ((*value as i64) >> shift) as f64;
        }
        for damaged in [3, packets.len() / 2] {
            let mut corrupted = bytes.clone();
            corrupt(&mut corrupted, damaged);
            let mut decoder = open(corrupted);
            let planes = decode(&mut decoder);
            assert_eq!(decoder.concealed, 0);
            assert_eq!(planes[0].len(), reference[0].len());
            let frame = damaged * samples..(damaged + 1) * samples;
            assert_same(&planes, &reference, 0..frame.start);
            // Repli effectif (sauf silence numérique, identique au Core et à l'XLL).
            let silent = reference
                .iter()
                .all(|plane| plane[frame.clone()].iter().all(|&v| v == 0.0));
            assert!(
                silent
                    || (0..planes.len())
                        .any(|c| planes[c][frame.clone()] != reference[c][frame.clone()]),
                "{} : paquet {damaged} non replié",
                path.display()
            );
            if comparable {
                assert_same(&planes, &core, frame.clone());
            }
            assert_same(&planes, &reference, frame.end..reference[0].len());
        }
        if !comparable {
            eprintln!("{} : repli sans référence du Core seul", path.display());
            continue;
        }
        eprintln!("{} : repli vérifié", path.display());
    }
}
