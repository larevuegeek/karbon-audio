use super::*;
use crate::decoder::{DecoderOptions, open_audio_decoder_from};
use std::io::Cursor;

const STEREO: &[u8] = include_bytes!("ac3_fixture_stereo.ac3");
const SURROUND: &[u8] = include_bytes!("ac3_fixture_51.eac3");

/// Valeurs de référence relevées sur la sortie de FFmpeg 9.1 (`-drc_scale 0 -f f32le`).
const STEREO_ENERGY: [f64; 2] = [1719.739036, 619.0050265];
const STEREO_SAMPLES: [[f32; 2]; 4] = [
    [1.679273555e-05, -0.07824359089],
    [-0.4329798818, -0.2524325252],
    [0.4329817891, -0.2524058521],
    [0.4329683781, 0.2524060011],
];
const SURROUND_ENERGY: [f64; 6] = [
    1100.942113, 1100.610749, 1100.269576, 1096.560429, 1100.249742, 1100.71752,
];
const SURROUND_SAMPLES: [[f32; 6]; 4] = [
    [-0.1121526659, -0.01935689896, 0.1229919419, 0.1237029806, -0.09551145881, 0.1025632396],
    [0.03342978656, 0.3107714653, 0.3968165517, -0.2213413119, -0.06670178473, -0.3308160007],
    [0.3284783363, 0.3733880222, 0.3968174458, -0.1778762639, 0.3748963475, 0.3308129013],
    [-0.03343437612, 0.04184368625, -0.05012034625, -0.2212911248, -0.06671990454, 0.07492910326],
];
const PROBES: [usize; 4] = [1000, 5000, 9000, 14000];

/// Décode tout le flux : échantillons par canal.
fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<Vec<f32>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    planes
}

fn open(bytes: &[u8]) -> Ac3Decoder {
    Ac3Decoder::from_source(Box::new(Cursor::new(bytes.to_vec()))).unwrap()
}

fn check_reference<const N: usize>(planes: &[Vec<f32>], energy: [f64; N], samples: [[f32; N]; 4]) {
    assert_eq!(planes.len(), N);
    for (channel, plane) in planes.iter().enumerate() {
        assert_eq!(plane.len(), 16_896);
        let ours: f64 = plane.iter().map(|&value| f64::from(value) * f64::from(value)).sum();
        assert!((ours - energy[channel]).abs() < 1e-6 * energy[channel], "énergie du canal {channel}");
        for (probe, expected) in PROBES.iter().zip(&samples) {
            assert!((plane[*probe] - expected[channel]).abs() < 1e-6, "canal {channel}, échantillon {probe}");
        }
    }
}

#[test]
fn decodes_ac3_and_eac3_fixtures_like_ffmpeg_with_wave_channel_order() {
    let mut decoder = open(STEREO);
    assert_eq!(decoder.spec().sample_rate, 48_000);
    assert_eq!(decoder.spec().format, crate::decoder::SampleFormat::Float);
    check_reference(&decode_all(&mut decoder), STEREO_ENERGY, STEREO_SAMPLES);
    let mut decoder = open(SURROUND);
    check_reference(&decode_all(&mut decoder), SURROUND_ENERGY, SURROUND_SAMPLES);
}

#[test]
fn seeks_to_the_exact_sample() {
    for bytes in [STEREO, SURROUND] {
        let linear = decode_all(&mut open(bytes));
        let mut decoder = open(bytes);
        for target in [0usize, 1, 255, 1535, 1536, 7000, 16_895, 3000] {
            assert_eq!(decoder.seek(target as u64).unwrap(), target as u64);
            let rest = decode_all(&mut decoder);
            for (channel, plane) in rest.iter().enumerate() {
                assert_eq!(plane.len(), 16_896 - target);
                // Seul le dither (bruit faible des signaux tonaux) peut différer ; un décalage
                // d'un échantillon ferait tomber le rapport signal/bruit sous 20 dB.
                let reference = &linear[channel][target..];
                let error: f64 = plane.iter().zip(reference).map(|(a, b)| f64::from(a - b).powi(2)).sum();
                let energy: f64 = reference.iter().map(|b| f64::from(*b).powi(2)).sum();
                let snr = 10.0 * (energy / error.max(1e-30)).log10();
                assert!(snr > 60.0 || plane.len() < 256, "cible {target}, canal {channel} : {snr:.1} dB");
            }
        }
        assert_eq!(decoder.seek(1 << 40).unwrap(), 16_896);
        assert!(decoder.next_block().unwrap().is_none());
    }
}

/// Enveloppe RIFF/WAVE d'un chunk `fmt ` et d'un chunk `data`.
fn wave(format: &[u8], data: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend(((4 + 8 + format.len() + 8 + data.len()) as u32).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend((format.len() as u32).to_le_bytes());
    bytes.extend(format);
    bytes.extend(b"data");
    bytes.extend((data.len() as u32).to_le_bytes());
    bytes.extend(data);
    bytes
}

/// Rafales IEC 61937 : préambule, trame en mots little-endian, bourrage jusqu'à 6144 octets.
fn spdif(stream: &[u8], frame_len: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for frame in stream.chunks(frame_len) {
        let start = bytes.len();
        bytes.extend([0x72, 0xF8, 0x1F, 0x4E, 0x01, 0x00]);
        bytes.extend(((frame.len() * 8) as u16).to_le_bytes());
        for pair in frame.chunks(2) {
            bytes.extend([pair.get(1).copied().unwrap_or(0), pair[0]]);
        }
        bytes.resize(start + 6144, 0);
    }
    bytes
}

#[test]
fn reads_ac3_in_wave_format_0x2000_and_spdif_bursts_through_the_factory() {
    let raw = decode_all(&mut open(STEREO));
    let format_2000 = [0x00, 0x20, 2, 0, 0x80, 0xBB, 0, 0, 0x00, 0x5E, 0, 0, 0, 3, 0, 0];
    let pcm16 = [1, 0, 2, 0, 0x80, 0xBB, 0, 0, 0x00, 0xEE, 2, 0, 4, 0, 16, 0];
    for bytes in [wave(&format_2000, STEREO), wave(&pcm16, &spdif(STEREO, 768))] {
        let source = Box::new(Cursor::new(bytes));
        let mut decoder = open_audio_decoder_from(source, DecoderOptions::default()).unwrap();
        assert_eq!(decode_all(decoder.as_mut()), raw);
    }
}

#[test]
fn decodes_byte_swapped_streams_and_skips_garbage_between_frames() {
    let raw = decode_all(&mut open(STEREO));
    let swapped: Vec<u8> = STEREO.chunks(2).flat_map(|pair| [pair[1], pair[0]]).collect();
    assert_eq!(decode_all(&mut open(&swapped)), raw);
    let mut noisy = vec![0x0B, 0x77, 0x12, 0x34, 0x56];
    for frame in STEREO.chunks(768) {
        noisy.extend(frame);
        noisy.extend([0x0B, 0x77, 0xFF, 0x00, 0x13]);
    }
    assert_eq!(decode_all(&mut open(&noisy)), raw);
}

#[test]
fn conceals_damaged_and_truncated_frames_without_changing_the_duration() {
    let mut damaged = STEREO.to_vec();
    damaged[768 * 4 + 300] ^= 0x5A;
    let truncated = &STEREO[..STEREO.len() - 500];
    for bytes in [&damaged[..], truncated] {
        let planes = decode_all(&mut open(bytes));
        assert_eq!(planes[0].len(), 16_896);
        assert!(planes.iter().flatten().all(|value| value.is_finite()));
    }
}

#[test]
fn applies_dynamic_range_compression_only_on_request() {
    let full = decode_all(&mut open(STEREO));
    let mut decoder = open(STEREO);
    decoder.set_dynamic_range_scale(1.0);
    // Le codeur de FFmpeg n'émet pas de dynrng : le gain unité laisse la sortie inchangée.
    assert_eq!(decode_all(&mut decoder), full);
}

#[test]
fn never_panics_on_corrupted_or_truncated_streams() {
    let mut state = 0x1234_5678u32;
    let mut next = move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state >> 8
    };
    // Un long flux franchit les limites du tampon de lecture (64 Kio).
    let long: Vec<u8> = STEREO.iter().chain(SURROUND).copied().cycle().take(25 * 16_896).collect();
    for (source, rounds) in [(STEREO, 300), (SURROUND, 300), (&long[..], 20)] {
        for round in 0..rounds {
            let mut bytes = source.to_vec();
            let flips = 1 + next() as usize % (40 * rounds / 20);
            for _ in 0..flips {
                let position = next() as usize % bytes.len();
                bytes[position] = next() as u8;
            }
            if round % 3 == 0 {
                bytes.truncate(next() as usize % bytes.len());
            }
            let Ok(mut decoder) = Ac3Decoder::from_source(Box::new(Cursor::new(bytes))) else {
                continue;
            };
            let mut total = 0;
            while let Ok(Some(block)) = decoder.next_block() {
                total += block.frames;
                assert!(total <= 1 << 20);
            }
            let _ = decoder.seek(u64::from(next() % 20_000));
            while let Ok(Some(_)) = decoder.next_block() {}
        }
    }
}

#[test]
fn estimates_the_duration_from_the_first_units() {
    for fixture in [STEREO, SURROUND] {
        // Court : toutes les unités sont lues. Long (à débit fixe) : même durée que décodé.
        for repeats in [1, 12] {
            let mut decoder = open(&fixture.repeat(repeats));
            assert_eq!(decoder.total_frames(), None);
            assert_eq!(decoder.estimated_total_frames(), Some(16_896 * repeats as u64));
            assert_eq!(decode_all(&mut decoder)[0].len(), 16_896 * repeats);
        }
    }
    // Le début reste intact : l'estimation ne consomme rien.
    let mut decoder = open(STEREO);
    check_reference(&decode_all(&mut decoder), STEREO_ENERGY, STEREO_SAMPLES);
}
