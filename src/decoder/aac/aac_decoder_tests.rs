use super::aac_huffman_tables::{SCALEFACTOR, SPECTRUM_1};
use super::*;
use crate::decoder::PacketDecoder;
use std::f64::consts::PI;

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn push(&mut self, value: u32, count: usize) -> &mut Self {
        for bit in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if value >> bit & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
        self
    }

    fn word(&mut self, word: u32) -> &mut Self {
        self.push(word & 0xFF_FFFF, (word >> 24) as usize)
    }
}

/// ASC LC 44,1 kHz pour une configuration de canaux.
fn lc_config(channels: u32) -> Vec<u8> {
    let mut writer = BitWriter::default();
    writer.push(2, 5).push(4, 4).push(channels, 4).push(0, 3);
    writer.bytes
}

/// Flux de canal silencieux : fenêtre longue sinus, aucune bande.
fn silent_ics(writer: &mut BitWriter) {
    writer.push(100, 8).push(0, 1).push(0, 2).push(0, 1).push(0, 6).push(0, 1);
    writer.push(0, 3); // impulsions, TNS, contrôle de gain
}

/// Flux de canal à un seul coefficient : X[0] = 2^25 (gain global 200, livre 1, valeur 1).
fn single_coefficient_ics(writer: &mut BitWriter) {
    writer.push(200, 8).push(0, 1).push(0, 2).push(0, 1).push(1, 6).push(0, 1);
    writer.push(1, 4).push(1, 5); // une section, livre 1, une bande
    writer.word(SCALEFACTOR[60]); // écart nul
    writer.push(0, 3);
    writer.word(SPECTRUM_1[2 * 27 + 9 + 3 + 1]); // (1, 0, 0, 0)
}

fn end(writer: &mut BitWriter) -> Vec<u8> {
    writer.push(7, 3);
    writer.bits = 0;
    std::mem::take(&mut writer.bytes)
}

#[test]
fn decodes_silent_stereo_frame() {
    let mut decoder = AacDecoder::new(&lc_config(2)).unwrap();
    assert_eq!(decoder.frame_length(), 1024);
    let mut writer = BitWriter::default();
    writer.push(1, 3).push(0, 4).push(0, 1);
    silent_ics(&mut writer);
    silent_ics(&mut writer);
    let packet = end(&mut writer);
    let block = decoder.decode(&packet).unwrap();
    assert_eq!(block.frames, 1024);
    assert_eq!(block.spec.channels, 2);
    for channel in 0..2 {
        assert!(block.float_plane(channel).unwrap().iter().all(|&value| value == 0.0));
    }
}

/// Sortie attendue d'une impulsion spectrale X[0] = 2^25 : IMDCT 2/N, normalisation 2^-15.
fn impulse(n: usize) -> f64 {
    let x = (2.0 * PI / 2048.0 * (n as f64 + 512.5) * 0.5).cos();
    x * 2f64.powi(25) / 1024.0 / 32768.0
}

fn sine(n: usize) -> f64 {
    (PI * (n as f64 + 0.5) / 2048.0).sin()
}

#[test]
fn decodes_single_coefficient_through_filterbank() {
    let mut decoder = AacDecoder::new(&lc_config(1)).unwrap();
    let mut writer = BitWriter::default();
    writer.push(0, 3).push(0, 4);
    single_coefficient_ics(&mut writer);
    let packet = end(&mut writer);
    let block = decoder.decode(&packet).unwrap();
    let first = block.float_plane(0).unwrap().to_vec();
    for (n, &value) in first.iter().enumerate() {
        let expected = impulse(n) * sine(n);
        assert!((f64::from(value) - expected).abs() < 1e-5, "n = {n} : {value} au lieu de {expected}");
    }
    // Trame suivante vide : seule la seconde moitié fenêtrée sort.
    writer.push(0, 3).push(0, 4);
    silent_ics(&mut writer);
    let packet = end(&mut writer);
    let block = decoder.decode(&packet).unwrap();
    for (n, &value) in block.float_plane(0).unwrap().iter().enumerate() {
        let expected = impulse(1024 + n) * sine(1024 + n);
        assert!((f64::from(value) - expected).abs() < 1e-5, "n = {n} : {value} au lieu de {expected}");
    }
    // Après reset, plus de recouvrement.
    decoder.reset();
    let block = decoder.decode(&packet).unwrap();
    assert!(block.float_plane(0).unwrap().iter().all(|&value| value == 0.0));
}

#[test]
fn routes_five_one_channels_in_wav_order() {
    let mut decoder = AacDecoder::new(&lc_config(6)).unwrap();
    assert_eq!(decoder.spec().channels, 6);
    let mut writer = BitWriter::default();
    // Centre (SCE) non nul, puis CPE avant, CPE arrière et LFE silencieux.
    writer.push(0, 3).push(0, 4);
    single_coefficient_ics(&mut writer);
    for _ in 0..2 {
        writer.push(1, 3).push(0, 4).push(0, 1);
        silent_ics(&mut writer);
        silent_ics(&mut writer);
    }
    writer.push(3, 3).push(0, 4);
    silent_ics(&mut writer);
    let packet = end(&mut writer);
    let block = decoder.decode(&packet).unwrap();
    for channel in 0..6 {
        let energy: f32 = block.float_plane(channel).unwrap().iter().map(|value| value * value).sum();
        assert_eq!(energy > 0.0, channel == 2, "canal {channel}");
    }
}

#[test]
fn skips_auxiliary_elements_and_detects_sbr_fill() {
    let mut decoder = AacDecoder::new(&lc_config(1)).unwrap();
    assert!(!decoder.sbr_detected());
    let mut writer = BitWriter::default();
    // DSE aligné de 2 octets, FIL SBR de 3 octets, puis le canal.
    writer.push(4, 3).push(0, 4).push(1, 1).push(2, 8);
    let aligned = writer.bits.next_multiple_of(8) - writer.bits;
    writer.push(0, aligned).push(0xABCD, 16);
    writer.push(6, 3).push(3, 4).push(13, 4).push(0, 20);
    writer.push(0, 3).push(0, 4);
    silent_ics(&mut writer);
    let packet = end(&mut writer);
    decoder.decode(&packet).unwrap();
    assert!(decoder.sbr_detected());
}

#[test]
fn rejects_unsupported_configurations() {
    // SSR, type d'objet 3.
    assert!(AacDecoder::new(&[0x1A, 0x10]).is_err());
    assert!(AacDecoder::new(&[]).is_err());
}

#[test]
fn never_panics_on_malformed_packets() {
    let mut writer = BitWriter::default();
    writer.push(1, 3).push(0, 4).push(1, 1);
    writer.push(0, 1).push(2, 2).push(1, 1).push(15, 4).push(0b1010101, 7).push(1, 2);
    let valid = {
        let mut writer = BitWriter::default();
        writer.push(0, 3).push(0, 4);
        single_coefficient_ics(&mut writer);
        end(&mut writer)
    };
    for configuration in [1, 2, 6, 7] {
        let mut decoder = AacDecoder::new(&lc_config(configuration)).unwrap();
        for length in 0..valid.len() {
            let _ = decoder.decode(&valid[..length]);
        }
        let mut state = 0x1234_5678u32;
        for round in 0..4000 {
            let length = round % 300;
            let packet: Vec<u8> = (0..length)
                .map(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (state >> 16) as u8
                })
                .collect();
            if let Ok(block) = decoder.decode(&packet) {
                assert_eq!(block.frames, 1024);
            }
        }
        let _ = decoder.decode(&writer.bytes);
    }
}

#[test]
fn decodes_960_sample_frames() {
    // LC 48 kHz mono, frameLengthFlag = 1.
    let mut writer = BitWriter::default();
    writer.push(2, 5).push(3, 4).push(1, 4).push(0b100, 3);
    let mut decoder = AacDecoder::new(&writer.bytes).unwrap();
    assert_eq!(decoder.frame_length(), 960);
    let mut writer = BitWriter::default();
    writer.push(0, 3).push(0, 4);
    single_coefficient_ics(&mut writer);
    let packet = end(&mut writer);
    let block = decoder.decode(&packet).unwrap();
    assert_eq!(block.frames, 960);
    let energy: f32 = block.float_plane(0).unwrap().iter().map(|value| value * value).sum();
    assert!(energy > 0.0);
}
