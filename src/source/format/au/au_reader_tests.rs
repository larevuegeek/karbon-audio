use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::decoder::{AudioSpec, DecoderOptions, SampleFormat, open_audio_decoder_from};
use std::io::Cursor;

fn file(encoding: u32, channels: u32, annotation: &[u8], size: Option<u32>, data: &[u8]) -> Vec<u8> {
    let mut bytes = AU_MAGIC.to_vec();
    bytes.extend((HEADER_LEN + annotation.len() as u32).to_be_bytes());
    bytes.extend(size.unwrap_or(data.len() as u32).to_be_bytes());
    bytes.extend(encoding.to_be_bytes());
    bytes.extend(8_000u32.to_be_bytes());
    bytes.extend(channels.to_be_bytes());
    bytes.extend_from_slice(annotation);
    bytes.extend_from_slice(data);
    bytes
}

fn decode(bytes: Vec<u8>) -> (AudioSpec, Vec<Vec<i32>>, Vec<Vec<f32>>) {
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    let spec = decoder.spec();
    let channels = usize::from(spec.channels);
    let (mut ints, mut floats) = (vec![Vec::new(); channels], vec![Vec::new(); channels]);
    while let Some(block) = decoder.next_block().unwrap() {
        for channel in 0..channels {
            if let Some(plane) = block.int_plane(channel) {
                ints[channel].extend_from_slice(plane);
            }
            if let Some(plane) = block.float_plane(channel) {
                floats[channel].extend_from_slice(plane);
            }
        }
    }
    (spec, ints, floats)
}

#[test]
fn detects_au_and_maps_its_encodings_to_codecs() {
    for (encoding, codec) in [
        (1, AudioCodec::G711Mulaw),
        (3, AudioCodec::Pcm),
        (6, AudioCodec::Pcm),
        (27, AudioCodec::G711Alaw),
        (23, AudioCodec::Unknown), // ADPCM G.721
    ] {
        let analysis = read_audio_analysis_from(Cursor::new(file(encoding, 1, &[], None, &[0; 4]))).unwrap();
        assert_eq!(analysis.format, AudioFormatResult::Detected(AudioFileFormat::Au), "{encoding}");
        assert_eq!(analysis.codec, codec, "{encoding}");
    }
}

#[test]
fn decodes_signed_big_endian_integers_after_the_annotation() {
    // 8 bits signés (contrairement au WAVE) puis 16 bits big-endian, stéréo.
    let (spec, ints, _) = decode(file(2, 2, b"commentaire\0", None, &[0x80, 0x7F, 0xFF, 0x01]));
    assert_eq!(spec.format, SampleFormat::Int { bits: 8 });
    assert_eq!(ints, vec![vec![-128, -1], vec![127, 1]]);

    let (spec, ints, _) = decode(file(3, 2, &[], None, &[0x80, 0x00, 0x7F, 0xFF]));
    assert_eq!((spec.sample_rate, spec.format), (8_000, SampleFormat::Int { bits: 16 }));
    assert_eq!(ints, vec![vec![-32_768], vec![32_767]]);
}

#[test]
fn decodes_big_endian_floats() {
    let mut data = 0.5f32.to_be_bytes().to_vec();
    data.extend((-0.25f32).to_be_bytes());
    let (spec, _, floats) = decode(file(6, 1, &[], None, &data));
    assert_eq!(spec.format, SampleFormat::Float);
    assert_eq!(floats, vec![vec![0.5, -0.25]]);
}

#[test]
fn an_unknown_or_wrong_size_reads_up_to_the_end_of_the_file() {
    let data = [0, 1, 0, 2, 0, 3];
    for size in [UNKNOWN_SIZE, 1_000] {
        let layout = read_au_layout(&mut Cursor::new(file(3, 1, &[], Some(size), &data))).unwrap();
        assert_eq!(layout.total_frames(), 3, "{size}");
    }
}

#[test]
fn rejects_a_header_shorter_than_24_bytes_or_without_channels() {
    let mut short = file(3, 1, &[], None, &[0; 2]);
    short[4..8].copy_from_slice(&16u32.to_be_bytes());
    assert_eq!(detect_au_format(&short), AudioFormatResult::Unknown);
    let error = read_au_layout(&mut Cursor::new(file(3, 0, &[], None, &[0; 2]))).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}
