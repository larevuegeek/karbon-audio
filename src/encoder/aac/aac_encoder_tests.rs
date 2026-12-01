//! L'encodeur AAC relu par le décodeur du crate : trames valides, signal fidèle, débit tenu.

use super::aac_codebooks::{band_bits, write_band};
use super::{AacEncoder, AacEncoderSettings};
use crate::decoder::{DecoderOptions, open_audio_decoder_from};
use crate::util::bit_writer::BitWriter;
use std::f32::consts::PI;
use std::io::Cursor;

/// Délai de l'encodeur : la première trame décodée est du silence.
const DELAY: usize = 1024;

fn encode(planes: &[Vec<f32>], sample_rate: u32, bitrate: u32) -> Vec<u8> {
    let mut encoder = AacEncoder::new(AacEncoderSettings::new(sample_rate, planes.len() as u16, bitrate)).unwrap();
    let mut output = Vec::new();
    // Par blocs irréguliers, comme un décodeur en amont.
    let frames = planes[0].len();
    let mut start = 0;
    for size in [700usize, 4096, 1, 1500].iter().cycle() {
        if start >= frames {
            break;
        }
        let end = (start + size).min(frames);
        let slices: Vec<&[f32]> = planes.iter().map(|plane| &plane[start..end]).collect();
        encoder.write(&slices, &mut output).unwrap();
        start = end;
    }
    encoder.finish(&mut output);
    output
}

fn decode(bytes: Vec<u8>) -> (u32, Vec<Vec<f32>>) {
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    let spec = decoder.spec();
    let mut planes = vec![Vec::new(); usize::from(spec.channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    (spec.sample_rate, planes)
}

/// Rapport signal/bruit (dB) de `decoded` face à `source`, décalé du délai, hors bords.
fn snr_db(source: &[f32], decoded: &[f32]) -> f64 {
    let (mut signal, mut noise) = (0.0f64, 0.0f64);
    for (index, &expected) in source.iter().enumerate().skip(4096).take(source.len() - 8192) {
        let error = f64::from(decoded[index + DELAY] - expected);
        signal += f64::from(expected).powi(2);
        noise += error * error;
    }
    10.0 * (signal / noise.max(1e-20)).log10()
}

fn tone(frequency: f32, sample_rate: u32, frames: usize, amplitude: f32) -> Vec<f32> {
    (0..frames).map(|n| amplitude * (2.0 * PI * frequency * n as f32 / sample_rate as f32).sin()).collect()
}

/// Bruit pseudo-aléatoire (LCG), reproductible.
fn noise(frames: usize, seed: u32, amplitude: f32) -> Vec<f32> {
    let mut state = seed;
    (0..frames)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            amplitude * ((state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        })
        .collect()
}

#[test]
fn counted_bits_match_written_bits_in_every_book() {
    let values: Vec<i32> = (0..64).map(|n| ((n * 37 % 23) - 11) * if n % 5 == 0 { 900 } else { 1 }).collect();
    for book in 1..=11u8 {
        for magnitude in [1, 2, 4, 7, 12, 20, 8191] {
            let band: Vec<i32> = values.iter().map(|&value| value.clamp(-magnitude, magnitude)).collect();
            let bits = band_bits(book, &band);
            if bits >= super::aac_codebooks::FORBIDDEN {
                continue;
            }
            let mut writer = BitWriter::with_capacity(256);
            write_band(&mut writer, book, &band);
            assert_eq!(writer.bit_len(), bits as usize, "livre {book}, amplitude {magnitude}");
        }
    }
}

#[test]
fn a_stereo_tone_comes_back_faithfully() {
    let rate = 48_000;
    let frames = rate as usize * 2;
    let planes = vec![tone(440.0, rate, frames, 0.5), tone(1250.0, rate, frames, 0.3)];
    let (decoded_rate, decoded) = decode(encode(&planes, rate, 128_000));

    assert_eq!(decoded_rate, rate);
    assert_eq!(decoded.len(), 2);
    // Toutes les trames, plus celle du délai.
    assert_eq!(decoded[0].len(), (frames.div_ceil(1024) + 1) * 1024);
    for (source, decoded) in planes.iter().zip(&decoded) {
        let snr = snr_db(source, decoded);
        assert!(snr > 30.0, "RSB {snr:.1} dB");
    }
}

#[test]
fn the_average_bitrate_is_held() {
    let rate = 44_100;
    let frames = rate as usize * 6;
    let planes = vec![noise(frames, 1, 0.3), noise(frames, 2, 0.3)];
    for bitrate in [96_000u32, 128_000, 192_000] {
        let bytes = encode(&planes, rate, bitrate);
        let seconds = frames as f64 / f64::from(rate);
        let measured = bytes.len() as f64 * 8.0 / seconds;
        let error = (measured - f64::from(bitrate)).abs() / f64::from(bitrate);
        assert!(error < 0.15, "{bitrate} visés, {measured:.0} mesurés");
    }
}

#[test]
fn music_like_material_keeps_a_good_ratio() {
    // Accord avec harmoniques et un peu de bruit : un signal réaliste, pas un cas d'école.
    let rate = 44_100;
    let frames = rate as usize * 3;
    let chord: Vec<f32> = (0..frames)
        .map(|n| {
            let t = n as f32 / rate as f32;
            [220.0f32, 277.2, 329.6, 440.0, 1318.5]
                .iter()
                .enumerate()
                .map(|(index, frequency)| 0.12 / (index as f32 + 1.0) * (2.0 * PI * frequency * t).sin())
                .sum::<f32>()
        })
        .collect();
    let hiss = noise(frames, 7, 0.01);
    let left: Vec<f32> = chord.iter().zip(&hiss).map(|(c, h)| c + h).collect();
    let right: Vec<f32> = chord.iter().zip(&hiss).map(|(c, h)| 0.8 * c - h).collect();
    let (_, decoded) = decode(encode(&[left.clone(), right.clone()], rate, 128_000));
    assert!(snr_db(&left, &decoded[0]) > 20.0);
    assert!(snr_db(&right, &decoded[1]) > 20.0);
}

#[test]
fn attacks_use_short_windows_without_smearing_the_silence_before() {
    // Silence, puis un claquement toutes les 0,25 s : le bruit ne doit pas s'étaler
    // loin devant (pré-écho), ce que les fenêtres courtes empêchent.
    let rate = 44_100;
    let frames = rate as usize * 2;
    let mut signal = vec![0.0f32; frames];
    let period = rate as usize / 4;
    for start in (period..frames - 2048).step_by(period) {
        for (offset, sample) in noise(400, start as u32, 0.7).into_iter().enumerate() {
            signal[start + offset] = sample * (-(offset as f32) / 120.0).exp();
        }
    }
    let (_, decoded) = decode(encode(std::slice::from_ref(&signal), rate, 96_000));
    for start in (period..frames - 2048).step_by(period) {
        // 1024 à 256 échantillons avant l'attaque : au-delà d'une fenêtre courte.
        let before: f32 = decoded[0][start + DELAY - 1024..start + DELAY - 256].iter().map(|v| v * v).sum();
        let attack: f32 = decoded[0][start + DELAY..start + DELAY + 400].iter().map(|v| v * v).sum();
        assert!(before < attack * 1e-3, "pré-écho à {start} : {before:e} face à {attack:e}");
    }
}

#[test]
fn mono_and_other_rates_decode() {
    for (rate, bitrate) in [(22_050u32, 48_000u32), (32_000, 64_000), (96_000, 128_000)] {
        let frames = rate as usize;
        let plane = tone(997.0, rate, frames, 0.4);
        let (decoded_rate, decoded) = decode(encode(std::slice::from_ref(&plane), rate, bitrate));
        assert_eq!(decoded_rate, rate);
        assert!(snr_db(&plane, &decoded[0]) > 20.0, "{rate} Hz");
    }
}

#[test]
fn settings_out_of_range_are_refused() {
    assert!(AacEncoder::new(AacEncoderSettings::new(44_000, 2, 128_000)).is_err());
    assert!(AacEncoder::new(AacEncoderSettings::new(44_100, 3, 128_000)).is_err());
    assert!(AacEncoder::new(AacEncoderSettings::new(44_100, 2, 4_000)).is_err());
    assert!(AacEncoder::new(AacEncoderSettings::new(8_000, 2, 320_000)).is_err());
}

/// Vitesse en release : `cargo test --release --lib encoder::aac -- --ignored --nocapture`.
#[test]
#[ignore]
fn encoding_speed() {
    let rate = 44_100;
    let frames = rate as usize * 60;
    let planes = vec![noise(frames, 3, 0.2), tone(440.0, rate, frames, 0.3)];
    let started = std::time::Instant::now();
    let bytes = encode(&planes, rate, 160_000);
    let elapsed = started.elapsed().as_secs_f64();
    eprintln!("60 s encodées en {elapsed:.2} s ({:.0}× temps réel), {} octets", 60.0 / elapsed, bytes.len());
}
