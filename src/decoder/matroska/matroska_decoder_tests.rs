use super::*;
use crate::decoder::open_audio_decoder_from;
use crate::source::format::matroska::matroska_test_file::{audio_track, cluster, element, file, simple_block, uint};
use std::io::Cursor;

/// Trame PCM 16 bits mono de `count` échantillons numérotés à partir de `first`.
fn pcm_frame(first: i16, count: i16) -> Vec<u8> {
    (first..first + count).flat_map(i16::to_le_bytes).collect()
}

fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<i32> {
    let mut samples = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        if block.frames > 0 {
            samples.extend_from_slice(&block.int_plane(0).unwrap()[..block.frames]);
        }
    }
    samples
}

/// 4 trames PCM de 100 échantillons à 1 kHz (100 ms chacune), une par cluster.
fn pcm_file(extra: &[Vec<u8>], last_group: Option<Vec<u8>>) -> Vec<u8> {
    let track = audio_track("A_PCM/INT/LIT", &[], 1000.0, 1, 16, extra);
    let mut clusters: Vec<_> = (0..3).map(|index| cluster(index * 100, &[simple_block(0, &pcm_frame(index as i16 * 100, 100))])).collect();
    clusters.push(cluster(300, &[last_group.unwrap_or_else(|| simple_block(0, &pcm_frame(300, 100)))]));
    file("matroska", &[track], None, &clusters)
}

#[test]
fn decodes_and_seeks_to_the_exact_sample() {
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(pcm_file(&[], None))), DecoderOptions::default()).unwrap();
    assert_eq!(decode_all(decoder.as_mut()), (0..400).collect::<Vec<_>>());
    assert_eq!(decoder.seek(257).unwrap(), 257);
    let rest = decode_all(decoder.as_mut());
    assert_eq!(rest.first(), Some(&257));
    assert_eq!(rest.len(), 143);
}

#[test]
fn removes_the_codec_delay_at_the_start_and_the_discard_padding_at_the_end() {
    // CodecDelay de 30 ms (30 échantillons) ; DiscardPadding de 20 ms sur le dernier bloc.
    let group = element(0xA0, &[element(0xA1, &[[0x81, 0, 0, 0].as_slice(), &pcm_frame(300, 100)].concat()), uint(0x75A2, 20_000_000)].concat());
    let bytes = pcm_file(&[uint(0x56AA, 30_000_000)], Some(group));
    let mut gapless = open_audio_decoder_from(Box::new(Cursor::new(bytes.clone())), DecoderOptions::default()).unwrap();
    assert_eq!(decode_all(gapless.as_mut()), (30..380).collect::<Vec<_>>());
    // Après un déplacement, la position 0 reste le premier échantillon utile.
    gapless.seek(0).unwrap();
    assert_eq!(decode_all(gapless.as_mut()).first(), Some(&30));

    let mut raw = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions { gapless: false }).unwrap();
    assert_eq!(decode_all(raw.as_mut()).len(), 400);
}

#[test]
fn skips_undecodable_frames_without_stopping() {
    // AAC-LC stéréo (configuration valide) mais trames illisibles.
    let track = audio_track("A_AAC", &[0x12, 0x10], 44_100.0, 2, 0, &[]);
    let clusters = [cluster(0, &[simple_block(0, &[0xFF; 7]), simple_block(23, &[0x00, 0x01])])];
    let bytes = file("matroska", &[track], None, &clusters);
    let mut decoder = MatroskaDecoder::from_source(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    while decoder.next_block().unwrap().is_some() {}
    assert!(decoder.decode_errors() >= 1);
}
