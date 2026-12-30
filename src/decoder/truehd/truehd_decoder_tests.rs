use super::super::truehd_layout::Speaker;
use super::super::truehd_test_streams::{self as synthetic, FULL, INDEPENDENT, Random, STEREO, SURROUND};
use super::super::truehd_units::is_major_unit;
use super::*;
use std::path::Path;

/// 5.1 à 48 kHz, 1 290 échantillons : la dernière unité est incomplète.
const SURROUND_FILE: &[u8] = include_bytes!("truehd_fixture_51.thd");
/// Stéréo à 96 kHz, 2 560 échantillons.
const STEREO_FILE: &[u8] = include_bytes!("truehd_fixture_stereo.mlp");

/// Signal encodé (par l'encodeur de FFmpeg) dans les deux fichiers ci-dessus.
fn source(channel: usize, frames: usize) -> Vec<i32> {
    let mut state = channel as u64 + 1;
    let slope = (channel as i32 + 2) * 37;
    (0..frames as i32)
        .map(|index| {
            state = (state * 1_103_515_245 + 12_345) & 0x7FFF_FFFF;
            let triangle = (index * slope % 4096 - 2048).abs() * 3000 - 3_072_000;
            triangle + (state >> 16) as i32 % 513 - 256
        })
        .collect()
}

fn split(mut stream: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    while !stream.is_empty() {
        let size = usize::from(u16::from_be_bytes([stream[0], stream[1]]) & 0xFFF) * 2;
        let (unit, rest) = stream.split_at(size);
        units.push(unit);
        stream = rest;
    }
    units
}

/// Le tampon contient-il une unité par laquelle le décodage peut commencer ?
fn is_major_sync(access_unit: &[u8]) -> bool {
    Units::new(access_unit).map_while(Result::ok).any(is_major_unit)
}

/// Tous les plans, et les contrôles sans perte réussis puis manqués.
fn decode<'a>(
    packets: impl IntoIterator<Item = &'a [u8]>,
    presentation: Presentation,
) -> (Vec<Vec<i32>>, [usize; 2]) {
    let mut decoder = Decoder::new(presentation);
    let (mut planes, mut checks) = (Vec::new(), [0; 2]);
    for packet in packets {
        let Some(block) = decoder.push(packet).unwrap() else {
            continue;
        };
        planes.resize(block.layout.channels(), Vec::new());
        for (all, plane) in planes.iter_mut().zip(decoder.planes()) {
            assert_eq!(plane.len(), block.frames);
            all.extend_from_slice(plane);
        }
        if let Some(intact) = decoder.verified() {
            checks[usize::from(!intact)] += 1;
        }
    }
    (planes, checks)
}

#[test]
fn decodes_ffmpeg_surround_losslessly() {
    let (planes, checks) = decode(split(SURROUND_FILE), Presentation::Full);
    assert_eq!(
        planes,
        (0..6)
            .map(|channel| source(channel, 1290))
            .collect::<Vec<_>>()
    );
    assert_eq!(checks, [2, 0]);
}

#[test]
fn decodes_ffmpeg_mlp_losslessly() {
    let (planes, checks) = decode(split(STEREO_FILE), Presentation::Stereo);
    assert_eq!(
        planes,
        (0..2)
            .map(|channel| source(channel, 2560))
            .collect::<Vec<_>>()
    );
    assert_eq!(checks, [1, 0]);
}

#[test]
fn the_block_describes_the_stream() {
    use Speaker::*;
    let mut decoder = Decoder::new(Presentation::Full);
    let block = decoder.push(split(SURROUND_FILE)[0]).unwrap().unwrap();
    assert_eq!(
        (block.sample_rate, block.frames, block.unit_frames),
        (48_000, 40, 40)
    );
    let speakers = [
        FrontLeft,
        FrontRight,
        FrontCenter,
        LowFrequency,
        SideLeft,
        SideRight,
    ];
    assert_eq!(block.layout.speakers(), speakers);
    assert_eq!(block.layout.wave_mask(), Some(0x60F));

    let block = decoder.push(split(STEREO_FILE)[0]).unwrap().unwrap();
    assert_eq!(
        (block.sample_rate, block.frames, block.unit_frames),
        (96_000, 80, 80)
    );
}

/// Empreintes de ce que FFmpeg décode des mêmes flux (échantillons calés sur 32 bits).
#[test]
fn decodes_synthetic_streams_like_ffmpeg() {
    use Presentation::*;
    let cases = [
        (STEREO, Stereo, 0xC629_6FBD_3CC5_5725u64),
        (SURROUND, Stereo, 0x02B7_31E3_30B9_A725),
        (SURROUND, Full, 0xF907_CEB6_014F_C225),
        (FULL, Stereo, 0x4512_FAB0_3ED6_5D25),
        (FULL, Surround, 0x1AB4_8318_A395_ED25),
        (FULL, Full, 0x81AD_B5AC_0891_5825),
        (INDEPENDENT, Stereo, 0xCD03_E449_4389_E325),
        (INDEPENDENT, Surround, 0x9D75_6838_CF06_2725),
        (INDEPENDENT, Full, 0xD81F_3EDB_E264_3625),
    ];
    for (index, (shape, presentation, expected)) in cases.into_iter().enumerate() {
        let stream = synthetic::stream(&shape, 7919, 40);
        let (planes, _) = decode(split(&stream), presentation);
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        for frame in 0..planes[0].len() {
            for plane in &planes {
                hash = (hash ^ u64::from((plane[frame] << 8) as u32)).wrapping_mul(0x100_0000_01B3);
            }
        }
        assert_eq!(hash, expected, "cas {index}");
    }
}

#[test]
fn grouped_units_give_the_same_samples() {
    let alone = decode(split(SURROUND_FILE), Presentation::Full);
    // Une trame AC-3 (48 kHz, 32 kbit/s) entrelacée, et du bourrage à la fin.
    let mut grouped = vec![0; 128];
    grouped[..6].copy_from_slice(&[0x0B, 0x77, 0, 0, 0, 8 << 3]);
    assert!(!is_major_sync(&grouped));
    grouped.extend(SURROUND_FILE);
    grouped.extend([0; 6]);
    assert!(is_major_sync(&grouped));
    assert_eq!(decode([&grouped[..]], Presentation::Full).0, alone.0);
}

#[test]
fn waits_for_a_major_sync() {
    let units = split(SURROUND_FILE);
    let next_major = units
        .iter()
        .skip(1)
        .position(|unit| is_major_sync(unit))
        .unwrap()
        + 1;
    let mut decoder = Decoder::new(Presentation::Surround);
    decoder.push(units[0]).unwrap().unwrap();
    decoder.reset();
    for unit in &units[1..next_major] {
        assert!(decoder.push(unit).unwrap().is_none());
    }
    decoder.push(units[next_major]).unwrap().unwrap();
    assert_eq!(&decoder.planes()[1][..], &source(1, 1290)[next_major * 40..][..40]);
    assert_eq!(decoder.verified(), None);
}

#[test]
fn detects_any_changed_byte_then_recovers() {
    let units = split(SURROUND_FILE);
    let mut decoder = Decoder::new(Presentation::Full);
    for position in 0..units[0].len() {
        // Horodatage d'entrée changé avec la longueur intacte : la parité le voit aussi.
        let mut damaged = units[0].to_vec();
        damaged[position] ^= 0x10;
        if matches!(position, 4..8) {
            // Synchronisation majeure méconnaissable : unité ignorée, ou parité fausse.
            assert!(!matches!(decoder.push(&damaged), Ok(Some(_))));
        } else {
            assert!(decoder.push(&damaged).is_err(), "octet {position}");
        }
        assert!(decoder.push(units[1]).unwrap().is_none());
    }
    assert!(decoder.push(units[0]).unwrap().is_some());
    assert_eq!(
        decoder.push(&units[1][..units[1].len() - 1]).unwrap_err(),
        Error::Truncated
    );
}

/// Segments abîmés mais sommes de contrôle justes : tout le décodeur est exposé, avec les
/// contrôles de débordement des essais.
#[test]
fn survives_absurd_data_with_valid_checksums() {
    for (index, shape) in [STEREO, SURROUND, FULL, INDEPENDENT].iter().enumerate() {
        let damage = |random: &mut Random, segment: &mut Vec<u8>| {
            for _ in 0..random.below(3) {
                // Plutôt au début, où sont les en-têtes.
                let limit = if random.below(2) == 0 {
                    40
                } else {
                    segment.len()
                };
                let position = random.below(limit.min(segment.len()) as u32) as usize;
                segment[position] = random.next() as u8;
            }
            if random.below(20) == 0 {
                segment.truncate(random.below(segment.len() as u32 / 2) as usize * 2);
            }
        };
        let mut decoded = 0;
        for presentation in [Presentation::Stereo, Presentation::Full] {
            let mut decoder = Decoder::new(presentation);
            for unit in synthetic::altered_stream(shape, index as u64 + 99, 150, damage) {
                decoded += usize::from(matches!(decoder.push(&unit), Ok(Some(_))));
            }
        }
        assert!(decoded > 100, "trop peu d'unités décodées : {decoded}");
    }
}

#[test]
fn accepts_any_bytes() {
    let mut random = Random(42);
    let mut decoder = Decoder::new(Presentation::Full);
    for _ in 0..2000 {
        let size = random.below(300) as usize;
        let data: Vec<u8> = (0..size).map(|_| random.next() as u8).collect();
        is_major_sync(&data);
        let _ = decoder.push(&data);
    }
    // Beaucoup de minuscules unités : la mémoire reste bornée.
    let tiny = [0xF0, 0x03, 0, 0, 0, 0].repeat(100_000);
    assert!(matches!(decoder.push(&tiny), Err(Error::Unsupported(_))));
}

/// Écrit les flux synthétiques dans le dossier `TRUEHD_DUMP`, pour les comparer à un autre
/// décodeur.
#[test]
#[ignore = "produit des fichiers"]
fn writes_the_synthetic_streams() {
    let Ok(folder) = std::env::var("TRUEHD_DUMP") else {
        return;
    };
    let write = |name: &str, data: Vec<u8>| {
        std::fs::write(Path::new(&folder).join(name), data).unwrap();
    };
    write(
        "probe.thd",
        synthetic::noise_probe((0..256).map(|high| high << 15 | 0x2A5)),
    );
    let shapes = [
        ("stereo", STEREO),
        ("surround", SURROUND),
        ("full", FULL),
        ("independent", INDEPENDENT),
    ];
    for (name, shape) in shapes {
        for seed in 1..=8 {
            write(
                &format!("{name}{seed}.thd"),
                synthetic::stream(&shape, seed * 7919, 40),
            );
        }
    }
}
