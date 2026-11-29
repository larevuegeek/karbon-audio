use super::*;
use crate::source::format::dff::read_dff_layout;
use crate::source::format::dsf::read_dsf_layout;
use std::io::Cursor;

/// DSF stéréo, blocs de 4096 octets, `blocks` blocs par canal, bits LSB-first.
fn dsf(blocks: usize, total_bits: u64) -> Vec<u8> {
    let data_len = blocks * 2 * 4096;
    let mut file = Vec::new();
    file.extend_from_slice(b"DSD ");
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&((28 + 52 + 12 + data_len) as u64).to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&52u64.to_le_bytes());
    for value in [1u32, 0, 2, 2, 2_822_400, 1] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&total_bits.to_le_bytes());
    file.extend_from_slice(&4096u32.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&((12 + data_len) as u64).to_le_bytes());
    for block in 0..blocks {
        // Canal gauche : numéro d'octet ; canal droit : 0x01 (devient 0x80 en MSB-first).
        file.extend((0..4096).map(|index| ((block * 4096 + index) % 251) as u8));
        file.extend(std::iter::repeat_n(0x01u8, 4096));
    }
    file
}

fn collect(decoder: &mut DsdDecoder) -> (Vec<u8>, Vec<u8>, u64) {
    let (mut left, mut right, mut bits) = (Vec::new(), Vec::new(), 0);
    while let Some(block) = decoder.next_block().unwrap() {
        left.extend_from_slice(block.dsd_plane(0).unwrap());
        right.extend_from_slice(block.dsd_plane(1).unwrap());
        bits += block.frames as u64;
    }
    (left, right, bits)
}

#[test]
fn reads_dsf_blocks_reverses_bit_order_and_stops_at_the_sample_count() {
    // 2 blocs complets mais seulement 5000 octets significatifs par canal.
    let mut cursor = Cursor::new(dsf(2, 5000 * 8));
    let layout = read_dsf_layout(&mut cursor).unwrap();
    let mut decoder = DsdDecoder::new(Box::new(cursor), layout).unwrap();
    assert_eq!(decoder.spec().format, SampleFormat::Dsd);
    assert_eq!(decoder.total_frames(), Some(40_000));
    let (left, right, bits) = collect(&mut decoder);
    assert_eq!(bits, 40_000);
    assert_eq!(left.len(), 5000);
    let expected: Vec<u8> = (0..5000).map(|index| ((index % 251) as u8).reverse_bits()).collect();
    assert_eq!(left, expected);
    assert!(right.iter().all(|&byte| byte == 0x80));
}

#[test]
fn seeks_inside_a_dsf_block() {
    let mut cursor = Cursor::new(dsf(3, 3 * 4096 * 8));
    let layout = read_dsf_layout(&mut cursor).unwrap();
    let mut decoder = DsdDecoder::new(Box::new(cursor), layout).unwrap();
    // Bit 50 003 → octet 6250, au milieu du deuxième bloc.
    assert_eq!(decoder.seek(50_003).unwrap(), 50_000);
    let (left, _, bits) = collect(&mut decoder);
    assert_eq!(bits, (3 * 4096 - 6250) * 8);
    assert_eq!(left[0], ((6250 % 251) as u8).reverse_bits());
}

#[test]
fn reads_dff_interleaved_bytes() {
    let samples: Vec<u8> = (0..20_000u32).map(|index| index as u8).collect();
    let mut file = Vec::new();
    file.extend_from_slice(b"FRM8");
    let mut body = Vec::new();
    body.extend_from_slice(b"DSD ");
    body.extend_from_slice(b"FVER");
    body.extend_from_slice(&4u64.to_be_bytes());
    body.extend_from_slice(&0x0105_0000u32.to_be_bytes());
    let mut prop = Vec::new();
    prop.extend_from_slice(b"SND ");
    prop.extend_from_slice(b"FS  ");
    prop.extend_from_slice(&4u64.to_be_bytes());
    prop.extend_from_slice(&5_644_800u32.to_be_bytes());
    prop.extend_from_slice(b"CHNL");
    prop.extend_from_slice(&10u64.to_be_bytes());
    prop.extend_from_slice(&2u16.to_be_bytes());
    prop.extend_from_slice(b"SLFTSRGT");
    prop.extend_from_slice(b"CMPR");
    prop.extend_from_slice(&20u64.to_be_bytes());
    prop.extend_from_slice(b"DSD \x0fnot compressed\0");
    body.extend_from_slice(b"PROP");
    body.extend_from_slice(&(prop.len() as u64).to_be_bytes());
    body.extend_from_slice(&prop);
    body.extend_from_slice(b"DSD ");
    body.extend_from_slice(&(samples.len() as u64).to_be_bytes());
    body.extend_from_slice(&samples);
    file.extend_from_slice(&(body.len() as u64).to_be_bytes());
    file.extend_from_slice(&body);

    let mut cursor = Cursor::new(file);
    let layout = read_dff_layout(&mut cursor).unwrap();
    assert_eq!((layout.sample_rate, layout.channels), (5_644_800, 2));
    let mut decoder = DsdDecoder::new(Box::new(cursor), layout).unwrap();
    let (left, right, bits) = collect(&mut decoder);
    assert_eq!(bits, 10_000 * 8);
    assert_eq!(left, samples.iter().step_by(2).copied().collect::<Vec<_>>());
    assert_eq!(right, samples.iter().skip(1).step_by(2).copied().collect::<Vec<_>>());

    assert_eq!(decoder.seek(8 * 9_999).unwrap(), 8 * 9_999);
    let (left, _, _) = collect(&mut decoder);
    assert_eq!(left, [samples[2 * 9_999]]);
}
