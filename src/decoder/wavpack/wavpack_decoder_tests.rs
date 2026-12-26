use crate::decoder::lsb_bit_reader::LsbBitReader;
use super::wavpack_math::{exp2s, log2};
use super::wavpack_test_encoder::{TestPass, TestWavPack, block_bytes, encode_block, encode_wavpack, test_signal};
use crate::decoder::{AudioDecoder, DecoderOptions, SampleFormat, open_audio_decoder_from};
use crate::source::format::matroska::matroska_test_file::{audio_track, cluster, file, simple_block};
use crate::source::format::wavpack::{DSD_FLAG, FINAL_BLOCK, INITIAL_BLOCK};
use std::io::{self, Cursor};

fn open(bytes: &[u8]) -> io::Result<Box<dyn AudioDecoder>> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions::default())
}

/// Décode tout ; la première erreur interrompt.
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
    (0..channels).map(|channel| test_signal(len, bits, 17 + channel as u64)).collect()
}

fn passes(terms: &[i32]) -> Vec<TestPass> {
    terms.iter().map(|&term| TestPass { term, delta: 2 }).collect()
}

#[test]
fn decodes_mono_and_stereo_losslessly() {
    let cases = [
        (1, 2, 16, false, vec![18, 17, 2, 1]),
        (2, 2, 16, true, vec![-1, -2, -3, 3, 18, 17, 8]),
        (2, 3, 24, false, vec![17, 1, -1]),
        (1, 1, 8, false, vec![]),
        // Entiers 32 bits : les résidus doivent tenir sur 31 bits (au-delà, l'encodeur de
        // référence transmet les bits faibles à part).
        (2, 4, 28, true, vec![18, 2]),
    ];
    for (channels, bytes, bits, joint_stereo, terms) in cases {
        let input = signal(channels, 10_000, bits);
        let options = TestWavPack { bytes, joint_stereo, passes: passes(&terms), block_samples: 3000, ..TestWavPack::default() };
        let mut decoder = open(&encode_wavpack(&options, &input)).unwrap();
        assert_eq!(decoder.spec().format, SampleFormat::Int { bits: bytes * 8 });
        assert_eq!(decoder.total_frames(), Some(10_000));
        let output = decode_all(decoder.as_mut()).unwrap_or_else(|error| panic!("{channels} canaux, {bits} bits, termes {terms:?} : {error}"));
        assert_eq!(output, input, "{channels} canaux, {bits} bits, termes {terms:?}");
    }
}

#[test]
fn decodes_several_blocks_per_frame() {
    // 5 canaux : deux blocs stéréo et un bloc mono par trame.
    let input = signal(5, 5000, 16);
    let options = TestWavPack { joint_stereo: true, block_samples: 2048, ..TestWavPack::default() };
    let mut decoder = open(&encode_wavpack(&options, &input)).unwrap();
    assert_eq!(decoder.spec().channels, 5);
    assert_eq!(decode_all(decoder.as_mut()).unwrap(), input);
}

#[test]
fn seeks_to_the_exact_sample() {
    let input = signal(2, 12_000, 16);
    let options = TestWavPack { block_samples: 2500, ..TestWavPack::default() };
    let mut decoder = open(&encode_wavpack(&options, &input)).unwrap();
    for target in [7_777, 0, 2500, 11_999, 4_999] {
        assert_eq!(decoder.seek(target).unwrap(), target);
        let rest = decode_all(decoder.as_mut()).unwrap();
        assert_eq!(rest[1], input[1][target as usize..], "position {target}");
    }
    // Au-delà de la fin : borné, plus rien à rendre.
    assert_eq!(decoder.seek(50_000).unwrap(), 12_000);
    assert!(decoder.next_block().unwrap().is_none());
}

#[test]
fn reports_a_checksum_error_after_the_block_and_continues() {
    let input = signal(1, 3000, 16);
    let options = TestWavPack { block_samples: 1000, ..TestWavPack::default() };
    let mut bytes = encode_wavpack(&options, &input);
    // Somme de contrôle du deuxième bloc faussée.
    let second = bytes.windows(4).enumerate().filter(|(_, window)| window == b"wvpk").nth(1).unwrap().0;
    bytes[second + 28] ^= 1;
    let mut decoder = open(&bytes).unwrap();
    assert_eq!(decoder.next_block().unwrap().unwrap().int_plane(0).unwrap(), &input[0][..1000]);
    // Le bloc est rendu tel que décodé, l'erreur suit.
    assert_eq!(decoder.next_block().unwrap().unwrap().int_plane(0).unwrap(), &input[0][1000..2000]);
    assert_eq!(decoder.next_block().unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(decoder.next_block().unwrap().unwrap().int_plane(0).unwrap(), &input[0][2000..]);
}

#[test]
fn stops_cleanly_on_a_truncated_last_block() {
    let input = signal(2, 3000, 16);
    let options = TestWavPack { block_samples: 1000, ..TestWavPack::default() };
    let bytes = encode_wavpack(&options, &input);
    let mut decoder = open(&bytes[..bytes.len() - 40]).unwrap();
    let output = decode_all(decoder.as_mut()).unwrap();
    assert_eq!(output[0], input[0][..2000]);
}

#[test]
fn skips_foreign_bytes_and_stops_at_a_trailing_tag() {
    let input = signal(1, 3000, 16);
    let options = TestWavPack { block_samples: 1000, ..TestWavPack::default() };
    let bytes = encode_wavpack(&options, &input);
    let second = bytes.windows(4).enumerate().filter(|(_, window)| window == b"wvpk").nth(1).unwrap().0;
    let mut damaged = bytes[..second].to_vec();
    damaged.extend((0..300u32).map(|index| (index * 37 % 251) as u8));
    damaged.extend_from_slice(&bytes[second..]);
    damaged.extend_from_slice(b"APETAGEX\xD0\x07\x00\x00 tag de fin");
    let mut decoder = open(&damaged).unwrap();
    assert_eq!(decode_all(decoder.as_mut()).unwrap(), input);
}

/// Bloc DSD brut (mode 0) stéréo de `left.len()` octets par canal.
fn dsd_block(first: u64, left: &[u8], right: &[u8], flags: u32) -> Vec<u8> {
    let mut content = vec![0u8, 0];
    let mut crc = u32::MAX;
    for (&l, &r) in left.iter().zip(right) {
        content.extend([l, r]);
        crc = crc.wrapping_mul(3).wrapping_add(u32::from(l)).wrapping_mul(3).wrapping_add(u32::from(r));
    }
    // DSD64 : 44 100 octets par seconde, multipliés par 2³.
    content[0] = 3;
    let mut data = vec![0x0E | if content.len() % 2 == 1 { 0x40 } else { 0 }];
    let words = content.len().div_ceil(2);
    data[0] |= 0x80;
    data.extend([words as u8, (words >> 8) as u8, (words >> 16) as u8]);
    data.extend(&content);
    if content.len() % 2 == 1 {
        data.push(0);
    }
    block_bytes(first, 2048, left.len() as u32, flags | DSD_FLAG | 9 << 23 | INITIAL_BLOCK | FINAL_BLOCK, crc, &data)
}

#[test]
fn decodes_raw_dsd_blocks_and_seeks_to_the_byte() {
    let left: Vec<u8> = (0..2048u32).map(|index| (index * 7) as u8).collect();
    let right: Vec<u8> = (0..2048u32).map(|index| (index * 13 + 5) as u8).collect();
    let mut bytes = dsd_block(0, &left[..1024], &right[..1024], 0);
    bytes.extend(dsd_block(1024, &left[1024..], &right[1024..], 0));
    let mut decoder = open(&bytes).unwrap();
    assert_eq!(decoder.spec().format, SampleFormat::Dsd);
    assert_eq!(decoder.spec().sample_rate, 2_822_400);
    assert_eq!(decoder.total_frames(), Some(2048 * 8));
    let block = decoder.next_block().unwrap().unwrap();
    assert_eq!(block.frames, 1024 * 8);
    assert_eq!(block.dsd_plane(1).unwrap(), &right[..1024]);
    // Position arrondie à l'octet.
    assert_eq!(decoder.seek(1500 * 8 + 3).unwrap(), 1500 * 8);
    let block = decoder.next_block().unwrap().unwrap();
    assert_eq!(block.dsd_plane(0).unwrap(), &left[1500..]);
}

#[test]
fn decodes_matroska_wavpack_frames() {
    let input = signal(4, 4000, 16);
    let options = TestWavPack { joint_stereo: true, block_samples: 1000, ..TestWavPack::default() };
    // Trames Matroska : durée, puis drapeaux, somme et taille de chaque bloc (en-têtes réduits).
    let mut frames = Vec::new();
    for first in (0..4000).step_by(1000) {
        let mut frame = 1000u32.to_le_bytes().to_vec();
        for (index, pair) in [[0, 1], [2, 3]].iter().enumerate() {
            let planes: Vec<&[i32]> = pair.iter().map(|&channel| &input[channel][first..first + 1000]).collect();
            let position = if index == 0 { INITIAL_BLOCK } else { FINAL_BLOCK };
            let block = encode_block(&options, &planes, first as u64, 4000, position, &[]);
            frame.extend_from_slice(&block[24..32]);
            frame.extend(((block.len() - 32) as u32).to_le_bytes());
            frame.extend_from_slice(&block[32..]);
        }
        frames.push(frame);
    }
    let track = audio_track("A_WAVPACK4", &0x410u16.to_le_bytes(), 44_100.0, 4, 16, &[]);
    let clusters: Vec<_> = frames.iter().enumerate().map(|(index, frame)| cluster(index as u64 * 23, &[simple_block(0, frame)])).collect();
    let mut decoder = open(&file("matroska", &[track], None, &clusters)).unwrap();
    assert_eq!(decoder.spec().channels, 4);
    assert_eq!(decode_all(decoder.as_mut()).unwrap(), input);
}

#[test]
fn bit_reader_counts_ones_and_reads_truncated_codes() {
    // 0b0111 puis 0b1111_1111 : trois 1 terminés, puis huit 1 jusqu'à la limite.
    let data = [0b1111_0111, 0b0000_1111, 0xA5];
    let mut reader = LsbBitReader::new(&data);
    assert_eq!(reader.read_ones(17), 3);
    assert_eq!(reader.read_ones(8), 8);
    assert_eq!(reader.read_bits(4), 0);
    // Code tronqué dans 0..=5 : 2 bits, puis un bit de plus pour les valeurs hautes.
    let mut reader = LsbBitReader::new(&[0b0000_0001, 0, 0]);
    assert_eq!(reader.read_code(5), 1);
    let mut reader = LsbBitReader::new(&[0b0000_0111, 0, 0]);
    assert_eq!(reader.read_code(5), 5);
    assert!(!reader.overrun());
    let mut reader = LsbBitReader::new(&[0xFF]);
    assert_eq!(reader.read_ones(17), 8);
    assert!(reader.overrun());
}

#[test]
fn logarithms_and_exponentials_are_inverse() {
    assert_eq!(exp2s(9 << 8), 256);
    assert_eq!(exp2s(-(9 << 8)), -256);
    assert_eq!(log2(256), 9 << 8);
    assert_eq!(log2(0), 0);
    for value in [3u32, 100, 1000, 65_535, 1 << 20] {
        let back = exp2s(log2(value)) as f64;
        assert!((back / f64::from(value) - 1.0).abs() < 0.01, "{value} → {back}");
    }
}

#[test]
fn rejects_blocks_without_entropy_data() {
    // Bloc sans médianes ni flux de bits : rendu muet et signalé.
    let mut bytes = block_bytes(0, 100, 100, 1 | INITIAL_BLOCK | FINAL_BLOCK | 4 | 9 << 23, 0, &[]);
    bytes.extend(encode_wavpack(&TestWavPack::default(), &[vec![1; 100]]));
    let mut decoder = open(&bytes).unwrap();
    let block = decoder.next_block().unwrap().unwrap();
    assert!(block.int_plane(0).unwrap().iter().all(|&value| value == 0));
    assert!(decoder.next_block().is_err());
}

/// Durée de bloc abîmée (karbon-audio #1) : le bloc est sauté, sans réserver des gigaoctets.
#[test]
fn skips_a_block_with_an_impossible_duration() {
    let input = signal(2, 3000, 16);
    let options = TestWavPack { block_samples: 1000, ..TestWavPack::default() };
    let mut bytes = encode_wavpack(&options, &input);
    bytes[20..24].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
    let mut decoder = open(&bytes).unwrap();
    assert_eq!(decode_all(decoder.as_mut()).unwrap()[1], input[1][1000..]);
}
