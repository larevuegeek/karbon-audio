use super::*;

/// Lecture de référence, bit par bit, poids faible d'abord.
fn reference_bits(data: &[u8], position: u64, count: u32) -> u32 {
    (0..count).fold(0, |value, bit| {
        let index = position + u64::from(bit);
        let byte = data[(index / 8) as usize];
        value | (u32::from((byte >> (index % 8)) & 1) << bit)
    })
}

#[test]
fn reads_least_significant_bits_first_across_bytes() {
    let mut reader = VorbisBitReader::new(&[0b1010_1100, 0xFF, 0x01]);
    assert_eq!(reader.read(3).unwrap(), 0b100);
    assert_eq!(reader.read(5).unwrap(), 0b10101);
    assert_eq!(reader.read(9).unwrap(), 0x1FF);
    assert_eq!(reader.remaining(), 7);
    assert_eq!(reader.read(7).unwrap(), 0);
    assert_eq!(reader.read(0).unwrap(), 0);
    assert_eq!(reader.read(1).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn matches_bitwise_reference_for_all_widths() {
    let data: Vec<u8> = (0..300u32)
        .map(|value| (value.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let mut reader = VorbisBitReader::new(&data);
    let mut position = 0u64;
    let mut width = 1;
    while position + u64::from(width) <= 8 * data.len() as u64 {
        assert_eq!(
            reader.read(width).unwrap(),
            reference_bits(&data, position, width),
            "position {position}"
        );
        position += u64::from(width);
        assert_eq!(reader.remaining(), 8 * data.len() as u64 - position);
        width = width % 32 + 1;
    }
}

#[test]
fn peek_pads_with_zeros_and_consume_stops_at_the_end() {
    let mut reader = VorbisBitReader::new(&[0xF5]);
    assert_eq!(reader.read(4).unwrap(), 5);
    assert_eq!(reader.peek(10), 0xF);
    assert!(reader.consume(4).is_ok());
    assert_eq!(reader.peek(3), 0);
    assert!(reader.consume(1).is_err());
    assert!(reader.read_bool().is_err());
}
