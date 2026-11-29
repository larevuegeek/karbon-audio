use super::*;
use std::io::Cursor;

#[test]
fn rejects_streams_without_a_valid_frame() {
    let noise: Vec<u8> = (0..20_000u32).map(|value| (value.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let length = noise.len() as u64;
    assert!(Ac3StreamReader::open(Box::new(Cursor::new(noise)), 0, length).is_err());
}

#[test]
fn walks_units_and_skips_them_for_seeking() {
    let stream = include_bytes!("ac3_fixture_stereo.ac3").to_vec();
    let length = stream.len() as u64;
    let mut reader = Ac3StreamReader::open(Box::new(Cursor::new(stream)), 0, length).unwrap();
    let mut offsets = Vec::new();
    while let Some((info, unit)) = reader.next_unit().unwrap() {
        assert!(!info.damaged);
        assert_eq!(unit.len(), 768);
        offsets.push(info.offset);
    }
    assert_eq!(offsets.len(), 11);
    reader.reposition(0).unwrap();
    let mut skipped = Vec::new();
    while let Some((offset, _)) = reader.skip_unit().unwrap() {
        skipped.push(offset);
    }
    assert_eq!(skipped, offsets);
}
