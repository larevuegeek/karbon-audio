use crate::decoder::mpeg_audio::MpegAudioDecoder;
use crate::decoder::{AudioDecoder, DecoderOptions};
use std::io::Cursor;

const RATE: f64 = 44_100.0;
const FRAME: f64 = 1152.0 / RATE;

/// Trames MPEG-1 couche III muettes, en 44,1 kHz stéréo, au débit d'indice `bitrate`.
fn frames(count: usize, bitrate: u8) -> Vec<u8> {
    let kbps = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320][bitrate as usize];
    let mut frame = vec![0; 144_000 * kbps / 44_100];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, bitrate << 4, 0]);
    frame.repeat(count)
}

fn index(flags: u32, fields: &[u32]) -> Vec<u8> {
    let mut frame = frames(1, 9);
    frame[36..40].copy_from_slice(b"Xing");
    frame[40..44].copy_from_slice(&flags.to_be_bytes());
    for (i, field) in fields.iter().enumerate() {
        frame[44 + i * 4..48 + i * 4].copy_from_slice(&field.to_be_bytes());
    }
    frame
}

fn open(bytes: Vec<u8>) -> MpegAudioDecoder {
    MpegAudioDecoder::from_source(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap()
}

fn seconds(decoder: &mut MpegAudioDecoder) -> (f64, f64) {
    let announced = decoder.estimated_total_frames().unwrap_or(0) as f64 / RATE;
    let mut played = 0;
    while let Some(block) = decoder.next_block().unwrap() {
        played += block.frames;
    }
    (announced, played as f64 / RATE)
}

/// Deux MP3 mis bout à bout : l'index du premier ne coupe plus le second.
#[test]
fn an_index_left_by_another_file_does_not_end_the_track() {
    let first = frames(38, 9);
    let index_of = |count: u32, sound: &[u8]| index(3, &[count, sound.len() as u32 + 417]);
    let second = frames(3000, 9);
    let bytes = [index_of(38, &first), first, index_of(3000, &second), second].concat();
    let (announced, played) = seconds(&mut open(bytes));
    assert!((announced - 3038.0 * FRAME).abs() < 0.2, "durée annoncée : {announced}");
    assert!((played - 3038.0 * FRAME).abs() < 0.2, "son rendu : {played}");
}

#[test]
fn an_empty_index_is_measured() {
    for index in [index(1, &[0]), index(3, &[0, 0]), index(0, &[])] {
        let (announced, played) = seconds(&mut open([index, frames(2000, 5)].concat()));
        assert!((announced - 2000.0 * FRAME).abs() < 0.2, "durée annoncée : {announced}");
        assert!((played - 2000.0 * FRAME).abs() < 0.1, "son rendu : {played}");
    }
}

#[test]
fn a_right_index_is_kept() {
    let sound = frames(500, 9);
    let decoder = open([index(3, &[500, sound.len() as u32 + 417]), sound].concat());
    assert_eq!(decoder.total_frames(), Some(500 * 1152));
}

/// 60 s à 32 kbit/s puis 60 s à 320, sans index : durée de tout le fichier, saut au bon endroit.
#[test]
fn a_variable_bitrate_without_index_is_measured_and_sought() {
    let half = (60.0 / FRAME) as usize;
    let bytes = [frames(half, 1), frames(half, 14)].concat();
    let (announced, played) = seconds(&mut open(bytes.clone()));
    assert!((announced - 120.0).abs() < 1.0, "durée annoncée : {announced}");
    assert!((played - 120.0).abs() < 0.5, "son rendu : {played}");
    let mut decoder = open(bytes);
    let at = decoder.seek_near((55.0 * RATE) as u64).unwrap() as f64 / RATE;
    assert!((at - 55.0).abs() < 2.0, "arrivée à {at}");
    let rest = seconds(&mut decoder).1;
    assert!((rest - 65.0).abs() < 2.0, "reste {rest} s après 55 s");
}
