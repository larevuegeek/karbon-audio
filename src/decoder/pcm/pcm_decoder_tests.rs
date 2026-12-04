use super::*;
use crate::source::format::aiff::read_aiff_layout;
use crate::source::format::wave::read_wave_layout;
use std::io::Cursor;

fn wave(tag: u16, channels: u16, bits: u16, data: &[u8], extra_chunk: bool) -> Vec<u8> {
    let align = channels * bits / 8;
    let mut file = Vec::new();
    file.extend_from_slice(b"RIFF\0\0\0\0WAVE");
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&tag.to_le_bytes());
    file.extend_from_slice(&channels.to_le_bytes());
    file.extend_from_slice(&44_100u32.to_le_bytes());
    file.extend_from_slice(&(44_100 * u32::from(align)).to_le_bytes());
    file.extend_from_slice(&align.to_le_bytes());
    file.extend_from_slice(&bits.to_le_bytes());
    if extra_chunk {
        // Chunk de taille impaire : l'octet de bourrage doit être sauté.
        file.extend_from_slice(b"LIST\x03\0\0\0abc\0");
    }
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend_from_slice(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    file
}

fn decode_all(file: Vec<u8>, aiff: bool) -> (AudioSpec, Vec<Vec<i32>>, Vec<Vec<f32>>) {
    let mut cursor = Cursor::new(file);
    let layout = if aiff {
        read_aiff_layout(&mut cursor).unwrap()
    } else {
        read_wave_layout(&mut cursor).unwrap()
    };
    let mut decoder = PcmDecoder::new(Box::new(cursor), layout).unwrap();
    let spec = decoder.spec();
    let channels = usize::from(spec.channels);
    let mut ints = vec![Vec::new(); channels];
    let mut floats = vec![Vec::new(); channels];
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
fn decodes_wave_integers_of_every_width() {
    // 8 bits non signé : 0 → -128, 128 → 0, 255 → 127.
    let (spec, ints, _) = decode_all(wave(1, 1, 8, &[0, 128, 255], true), false);
    assert_eq!(spec.format, SampleFormat::Int { bits: 8 });
    assert_eq!(ints[0], [-128, 0, 127]);

    // 16 bits stéréo entrelacé : L = 1, R = -2, puis L = 32767, R = -32768.
    let data = [1, 0, 0xFE, 0xFF, 0xFF, 0x7F, 0x00, 0x80];
    let (_, ints, _) = decode_all(wave(1, 2, 16, &data, false), false);
    assert_eq!(ints, [vec![1, 32767], vec![-2, -32768]]);

    // 24 bits : -1 et 8 388 607.
    let data = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F];
    let (_, ints, _) = decode_all(wave(1, 1, 24, &data, false), false);
    assert_eq!(ints[0], [-1, 8_388_607]);

    let data = [0, 0, 0, 0x80, 0xFF, 0xFF, 0xFF, 0x7F];
    let (_, ints, _) = decode_all(wave(1, 1, 32, &data, false), false);
    assert_eq!(ints[0], [i32::MIN, i32::MAX]);
}

#[test]
fn decodes_wave_floats_and_ignores_a_partial_last_frame() {
    let mut data = Vec::new();
    data.extend_from_slice(&0.5f32.to_le_bytes());
    data.extend_from_slice(&(-1.0f32).to_le_bytes());
    data.extend_from_slice(&[1, 2]); // trame incomplète
    let (spec, _, floats) = decode_all(wave(3, 1, 32, &data, false), false);
    assert_eq!(spec.format, SampleFormat::Float);
    assert_eq!(floats[0], [0.5, -1.0]);
}

fn aiff(kind: &[u8; 4], compression: &[u8; 4], bits: u16, data: &[u8]) -> Vec<u8> {
    let mut file = Vec::new();
    file.extend_from_slice(b"FORM\0\0\0\0");
    file.extend_from_slice(kind);
    let compressed = kind == b"AIFC";
    file.extend_from_slice(b"COMM");
    file.extend_from_slice(&(if compressed { 24u32 } else { 18 }).to_be_bytes());
    file.extend_from_slice(&1u16.to_be_bytes());
    file.extend_from_slice(&((data.len() / usize::from(bits.div_ceil(8))) as u32).to_be_bytes());
    file.extend_from_slice(&bits.to_be_bytes());
    // 44 100 en flottant étendu : exposant 16383 + 15, mantisse 44100 << 48.
    file.extend_from_slice(&(16383u16 + 15).to_be_bytes());
    file.extend_from_slice(&(44_100u64 << 48).to_be_bytes());
    if compressed {
        file.extend_from_slice(compression);
        file.extend_from_slice(&[0, 0]); // nom Pascal vide + bourrage
    }
    file.extend_from_slice(b"SSND");
    file.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
    file.extend_from_slice(&[0; 8]);
    file.extend_from_slice(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_be_bytes());
    file
}

#[test]
fn decodes_aiff_big_endian_and_aifc_sowt() {
    let (spec, ints, _) = decode_all(aiff(b"AIFF", b"NONE", 16, &[0x80, 0x00, 0x00, 0x01]), true);
    assert_eq!(spec.sample_rate, 44_100);
    assert_eq!(ints[0], [-32768, 1]);

    let (_, ints, _) = decode_all(aiff(b"AIFC", b"sowt", 16, &[0x00, 0x80, 0x01, 0x00]), true);
    assert_eq!(ints[0], [-32768, 1]);

    let mut data = Vec::new();
    data.extend_from_slice(&0.25f32.to_be_bytes());
    let (_, _, floats) = decode_all(aiff(b"AIFC", b"fl32", 32, &data), true);
    assert_eq!(floats[0], [0.25]);
}

#[test]
fn seeks_exactly_to_a_frame() {
    let data: Vec<u8> = (0..10_000i16).flat_map(|value| value.to_le_bytes()).collect();
    let mut cursor = Cursor::new(wave(1, 1, 16, &data, false));
    let layout = read_wave_layout(&mut cursor).unwrap();
    let mut decoder = PcmDecoder::new(Box::new(cursor), layout).unwrap();
    assert_eq!(decoder.total_frames(), Some(10_000));
    assert_eq!(decoder.seek(7_777).unwrap(), 7_777);
    let block = decoder.next_block().unwrap().unwrap();
    assert_eq!(block.frames, 2_223);
    assert_eq!(block.int_plane(0).unwrap()[0], 7_777);
    assert_eq!(decoder.seek(50_000).unwrap(), 10_000);
    assert!(decoder.next_block().unwrap().is_none());
}

#[test]
fn converts_aiff_extended_sample_rates() {
    let encode = |rate: u64| {
        let mut bytes = [0u8; 10];
        let exponent = 63 - rate.leading_zeros() as u16;
        bytes[0..2].copy_from_slice(&(16383 + exponent).to_be_bytes());
        bytes[2..10].copy_from_slice(&(rate << (63 - exponent)).to_be_bytes());
        bytes
    };
    for rate in [8_000u64, 22_050, 44_100, 48_000, 88_200, 176_400, 192_000, 384_000] {
        assert_eq!(
            crate::source::format::aiff::extended_to_u32(&encode(rate)),
            Some(rate as u32)
        );
    }
}

#[test]
fn tolerates_sloppy_wave_headers() {
    // 20 bits utiles dans un conteneur de 3 octets.
    let data = [0x00, 0x10, 0x00, 0xF0, 0xFF, 0xFF];
    let mut file = wave(1, 1, 24, &data, false);
    file[34..36].copy_from_slice(&20u16.to_le_bytes());
    let (spec, ints, _) = decode_all(file, false);
    assert_eq!(spec.format, SampleFormat::Int { bits: 24 });
    assert_eq!(ints[0], [4_096, -16]);

    // Taille RIFF laissée à 0 par un enregistreur, octets par seconde faux.
    let mut file = wave(1, 1, 16, &[1, 0, 2, 0], false);
    file[4..8].copy_from_slice(&0u32.to_le_bytes());
    file[28..32].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(decode_all(file, false).1[0], [1, 2]);

    // Chunk fmt placé après les données.
    let file = wave(1, 1, 16, &[3, 0, 4, 0], false);
    let (fmt, data) = (file[12..36].to_vec(), file[36..].to_vec());
    let mut moved = file[..12].to_vec();
    moved.extend(data);
    moved.extend(fmt);
    assert_eq!(decode_all(moved, false).1[0], [3, 4]);
}
