use super::tta_test_encoder::{encode_frame, encode_header, encode_tta, test_signal};
use crate::decoder::{AudioDecoder, DecoderOptions, SampleFormat, open_audio_decoder_from};
use crate::source::format::matroska::matroska_test_file::{audio_track, cluster, element, float, simple_block, uint};
use crate::source::format::tta::TtaStream;
use std::io::{self, Cursor};

fn open(bytes: &[u8]) -> io::Result<Box<dyn AudioDecoder>> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions::default())
}

fn decode_all(decoder: &mut dyn AudioDecoder) -> io::Result<Vec<Vec<i32>>> {
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block()? {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    Ok(planes)
}

fn signal(channels: usize, len: usize, bits: u32) -> Vec<Vec<i32>> {
    (0..channels).map(|channel| test_signal(len, bits, 5 + channel as u64)).collect()
}

/// 2 450 Hz : trames de 2 560 échantillons, pour en avoir plusieurs à peu de frais.
const RATE: u32 = 2450;

#[test]
fn decodes_8_16_and_24_bits_from_mono_to_six_channels() {
    for (channels, bits) in [(1, 16), (2, 16), (2, 8), (2, 24), (6, 24)] {
        let input = signal(channels, 9000, bits);
        let mut decoder = open(&encode_tta(RATE, bits as u16, &input)).unwrap();
        assert_eq!(decoder.spec().format, SampleFormat::Int { bits: bits as u8 });
        assert_eq!(decoder.total_frames(), Some(9000));
        assert_eq!(decode_all(decoder.as_mut()).unwrap(), input, "{channels} canaux, {bits} bits");
    }
}

#[test]
fn seeks_to_the_exact_sample() {
    let input = signal(2, 9000, 16);
    let mut decoder = open(&encode_tta(RATE, 16, &input)).unwrap();
    for target in [6000, 0, 2560, 8999, 1234] {
        assert_eq!(decoder.seek(target).unwrap(), target);
        assert_eq!(decode_all(decoder.as_mut()).unwrap()[1], input[1][target as usize..], "position {target}");
    }
    assert_eq!(decoder.seek(20_000).unwrap(), 9000);
    assert!(decoder.next_block().unwrap().is_none());
}

/// Positions des trames d'un fichier sans ID3 : après l'en-tête et la table.
fn frame_offsets(bytes: &[u8]) -> Vec<usize> {
    let count = bytes[22..].len();
    let frames = u32::from_le_bytes(bytes[14..18].try_into().unwrap()).div_ceil(256 * RATE / 245) as usize;
    let mut offset = 22 + 4 * frames + 4;
    let mut offsets = Vec::new();
    for index in 0..frames {
        offsets.push(offset);
        offset += u32::from_le_bytes(bytes[22 + 4 * index..26 + 4 * index].try_into().unwrap()) as usize;
    }
    assert!(offset - 22 <= count);
    offsets
}

#[test]
fn reports_a_crc_error_after_the_frame_and_continues() {
    let input = signal(1, 7000, 16);
    let mut bytes = encode_tta(RATE, 16, &input);
    let offsets = frame_offsets(&bytes);
    // CRC de la deuxième trame faussé.
    bytes[offsets[2] - 1] ^= 0x10;
    let mut decoder = open(&bytes).unwrap();
    assert_eq!(decoder.next_block().unwrap().unwrap().int_plane(0).unwrap(), &input[0][..2560]);
    assert_eq!(decoder.next_block().unwrap().unwrap().int_plane(0).unwrap(), &input[0][2560..5120]);
    assert_eq!(decoder.next_block().unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(decoder.next_block().unwrap().unwrap().int_plane(0).unwrap(), &input[0][5120..]);
}

#[test]
fn stops_cleanly_on_a_truncated_file_and_skips_an_initial_id3_tag() {
    let input = signal(2, 7000, 16);
    let bytes = encode_tta(RATE, 16, &input);
    let mut decoder = open(&bytes[..bytes.len() - 10]).unwrap();
    assert_eq!(decode_all(decoder.as_mut()).unwrap()[0], input[0][..5120]);

    let mut tagged = b"ID3\x03\x00\x00\x00\x00\x01\x00".to_vec();
    tagged.resize(10 + 128, 0);
    tagged.extend_from_slice(&bytes);
    assert_eq!(decode_all(open(&tagged).unwrap().as_mut()).unwrap(), input);
}

#[test]
fn refuses_encrypted_files() {
    let stream = TtaStream { channels: 2, bits: 16, sample_rate: 44_100, total_samples: 100 };
    let mut bytes = encode_header(&stream, 2);
    bytes.extend([0; 64]);
    assert_eq!(open(&bytes).err().unwrap().kind(), io::ErrorKind::Unsupported);
}

#[test]
fn decodes_matroska_frames_and_the_shorter_last_one() {
    let input = signal(2, 6000, 16);
    let stream = TtaStream { channels: 2, bits: 16, sample_rate: RATE, total_samples: 6000 };
    let frames: Vec<Vec<u8>> = (0..6000).step_by(2560).map(|start| encode_frame(&stream, &input, start..(start + 2560).min(6000))).collect();
    let track = audio_track("A_TTA1", &[], f64::from(RATE), 2, 16, &[]);
    let clusters: Vec<_> = frames.iter().enumerate().map(|(index, frame)| cluster(index as u64 * 1045, &[simple_block(0, frame)])).collect();
    // Info : échelle à la milliseconde et durée du segment (6 000 / 2 450 s).
    let info = element(0x1549_A966, &[uint(0x2A_D7B1, 1_000_000), float(0x4489, 6000.0 * 1000.0 / f64::from(RATE))].concat());
    let segment = [info, element(0x1654_AE6B, &track), clusters.concat()].concat();
    let bytes = [element(0x1A45_DFA3, &element(0x4282, b"matroska")), element(0x1853_8067, &segment)].concat();
    let mut decoder = open(&bytes).unwrap();
    assert_eq!(decode_all(decoder.as_mut()).unwrap(), input);
}

/// Une trame trop petite pour sa durée est rendue muette, l'erreur suit.
#[test]
fn silences_a_frame_too_small_for_its_duration() {
    let stream = TtaStream { channels: 2, bits: 16, sample_rate: RATE, total_samples: 2560 };
    let mut decoder = super::tta_frame_decoder::TtaFrameDecoder::new(&stream);
    assert!(decoder.decode(&[0; 100], 2560, None).is_err());
    assert!(decoder.decode(&[0; 100], 2560, Some(2560)).is_err());
}
