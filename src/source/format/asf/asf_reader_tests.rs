use super::asf_packet::{AsfPayload, parse_packet};
use super::asf_test_file::{TestLayout, TestStream, build_asf, scramble};
use super::*;
use crate::source::codec::AudioCodec;
use std::io::Cursor;

/// Objets de tailles variées : plus petits qu'un paquet, puis s'étendant sur plusieurs paquets.
fn objects(count: usize, seed: u64) -> Vec<Vec<u8>> {
    let mut state = seed;
    (0..count)
        .map(|index| {
            let size = [40, 120, 200, 700, 1500, 3][index % 6];
            (0..size)
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (state >> 56) as u8
                })
                .collect()
        })
        .collect()
}

fn read_all(file: &[u8]) -> Vec<Vec<u8>> {
    let mut reader = AsfReader::open(Box::new(Cursor::new(file.to_vec()))).unwrap();
    let mut result = Vec::new();
    while let Some(object) = reader.next_object().unwrap() {
        result.push(object.data.to_vec());
    }
    result
}

#[test]
fn reassembles_objects_in_every_layout() {
    let stream = TestStream::wma_v2(100);
    let objects = objects(30, 7);
    for multiple in [false, true] {
        for error_correction in [false, true] {
            for explicit_length in [false, true] {
                for extended_stream in [false, true] {
                    for other_stream in [false, true] {
                        let layout = TestLayout {
                            packet_size: 300,
                            multiple_payloads: multiple,
                            error_correction,
                            explicit_length,
                            extended_stream,
                            other_stream,
                            ..TestLayout::default()
                        };
                        let file = build_asf(&stream, &objects, &layout);
                        assert_eq!(read_all(&file), objects, "{layout:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn splits_compressed_payloads_into_objects() {
    let stream = TestStream::wma_v2(100);
    let objects: Vec<Vec<u8>> = objects(24, 3).into_iter().map(|mut object| {
        object.truncate(90);
        object
    }).collect();
    for multiple in [false, true] {
        let layout = TestLayout {
            packet_size: 400,
            multiple_payloads: multiple,
            compressed: true,
            ..TestLayout::default()
        };
        assert_eq!(read_all(&build_asf(&stream, &objects, &layout)), objects);
    }
}

#[test]
fn unscrambles_audio_spread_objects() {
    let (span, packet, chunk) = (4usize, 64usize, 16usize);
    let mut stream = TestStream::wma_v2(64);
    stream.spread = Some((span as u8, packet as u16, chunk as u16));
    let objects = objects(12, 11)
        .into_iter()
        .map(|object| object.iter().cycle().take(span * packet).copied().collect::<Vec<u8>>())
        .collect::<Vec<_>>();
    let scrambled: Vec<Vec<u8>> = objects.iter().map(|object| scramble(object, span, packet, chunk)).collect();
    assert_ne!(scrambled, objects);
    let file = build_asf(&stream, &scrambled, &TestLayout::default());
    assert_eq!(read_all(&file), objects);
}

#[test]
fn returns_the_partial_last_object_of_a_truncated_file() {
    let stream = TestStream::wma_v2(100);
    let objects = objects(6, 5);
    let file = build_asf(&stream, &objects, &TestLayout::default());
    // Coupure au milieu du dernier objet (1500 + 3 octets en fin de flux).
    let cut = file.len() - 512 - 700;
    let result = read_all(&file[..cut]);
    assert_eq!(&result[..4], &objects[..4]);
    assert!(result.len() == 5 && objects[4].starts_with(&result[4]) && result[4].len() < objects[4].len());
}

#[test]
fn resumes_at_any_packet_from_the_next_object_start() {
    let stream = TestStream::wma_v2(100);
    let objects = objects(30, 9);
    let layout = TestLayout {
        packet_size: 300,
        multiple_payloads: true,
        ..TestLayout::default()
    };
    let file = build_asf(&stream, &objects, &layout);
    let mut reader = AsfReader::open(Box::new(Cursor::new(file))).unwrap();
    let mut linear = Vec::new();
    while let Some(object) = reader.next_object().unwrap() {
        linear.push((object.packet, object.data.to_vec()));
    }
    for (index, (packet, data)) in linear.iter().enumerate() {
        if index > 0 && linear[index - 1].0 == *packet {
            continue;
        }
        reader.seek_to_packet(*packet);
        let object = reader.next_object().unwrap().unwrap();
        assert_eq!((object.packet, object.data), (*packet, &data[..]));
    }
}

#[test]
fn identifies_wma_codecs_in_the_probe() {
    for (tag, codec) in [
        (0x0160, AudioCodec::Wma),
        (0x0161, AudioCodec::Wma),
        (0x0162, AudioCodec::Wma),
        (0x0163, AudioCodec::Wma),
        (0x000A, AudioCodec::Wma),
        (0x0055, AudioCodec::Unknown),
        (0x0001, AudioCodec::Unknown),
    ] {
        for extended_stream in [false, true] {
            let mut stream = TestStream::wma_v2(100);
            stream.format_tag = tag;
            let layout = TestLayout {
                extended_stream,
                ..TestLayout::default()
            };
            let file = build_asf(&stream, &objects(3, 1), &layout);
            let found = read_asf_codec(&mut Cursor::new(&file), 0).unwrap();
            assert_eq!(found, codec, "{tag:#x}");
        }
    }
    // En-tête tronqué ou abîmé : codec inconnu, sans erreur.
    let file = build_asf(&TestStream::wma_v2(100), &objects(3, 1), &TestLayout::default());
    for cut in [20, 40, 100, 200] {
        assert_eq!(read_asf_codec(&mut Cursor::new(&file[..cut]), 0).unwrap(), AudioCodec::Unknown);
    }
}

#[test]
fn parses_packets_without_reading_past_their_end() {
    let file = build_asf(&TestStream::wma_v2(100), &objects(6, 2), &TestLayout {
        multiple_payloads: true,
        ..TestLayout::default()
    });
    let mut payloads: Vec<AsfPayload> = Vec::new();
    // Chaque préfixe d'un paquet : jamais de panique, fragments dans la partie lue.
    let packet = &file[file.len() - 3 * 512..file.len() - 2 * 512];
    for length in 0..packet.len() {
        let _ = parse_packet(&packet[..length], 512, &mut payloads);
        for payload in &payloads {
            assert!(payload.start + payload.len <= length);
        }
    }
}

/// Mutations aléatoires d'un fichier valide : ni panique ni boucle sans fin.
#[test]
fn survives_corrupted_files() {
    let stream = TestStream::wma_v2(100);
    let file = build_asf(&stream, &objects(20, 4), &TestLayout {
        multiple_payloads: true,
        error_correction: true,
        ..TestLayout::default()
    });
    let mut state = 12345u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    for _ in 0..2000 {
        let mut corrupted = file.clone();
        for _ in 0..1 + next() % 8 {
            let position = next() % corrupted.len();
            corrupted[position] = next() as u8;
        }
        corrupted.truncate(corrupted.len() - next() % 600);
        let _ = read_asf_codec(&mut Cursor::new(&corrupted), 0);
        if let Ok(mut reader) = AsfReader::open(Box::new(Cursor::new(corrupted))) {
            let mut count = 0;
            while let Ok(Some(_)) = reader.next_object() {
                count += 1;
                assert!(count < 10_000);
            }
        }
    }
}
