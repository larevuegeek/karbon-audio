use super::*;

#[test]
fn reads_fields_across_byte_and_cache_boundaries() {
    // 0xA5 = 1010 0101, 0x3C = 0011 1100, puis 12 octets pour franchir le cache de 64 bits.
    let mut data = vec![0xA5, 0x3C];
    data.extend_from_slice(&[0xFF, 0x00, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x0F, 0x80]);
    let mut reader = BitReader::new(&data);
    assert_eq!(reader.read_bits(3).unwrap(), 0b101);
    assert_eq!(reader.read_bits(7).unwrap(), 0b0_0101_00);
    assert_eq!(reader.read_bits(6).unwrap(), 0b11_1100);
    assert_eq!(reader.position(), 16);
    assert_eq!(reader.read_bits(32).unwrap(), 0xFF00_1234);
    assert_eq!(reader.read_bits_u64(36).unwrap(), 0x5_6789_ABCD);
    assert_eq!(reader.read_bits(12).unwrap(), 0xEF0);
    assert_eq!(reader.read_signed(4).unwrap(), 0);
    assert_eq!(reader.read_signed(4).unwrap(), -1);
    assert_eq!(reader.read_bit().unwrap(), true);
    assert_eq!(reader.remaining_bits(), 7);
    assert!(reader.read_bits(8).is_err());
}

#[test]
fn reads_unary_codes_including_long_runs_of_zeros() {
    // 1 | 01 | 0001 | puis 70 zéros et un 1.
    let mut data = vec![0b1010_0010];
    data.extend_from_slice(&[0; 8]);
    data.push(0b0000_0100);
    let mut reader = BitReader::new(&data);
    assert_eq!(reader.read_unary().unwrap(), 0);
    assert_eq!(reader.read_unary().unwrap(), 1);
    assert_eq!(reader.read_unary().unwrap(), 3);
    // Restent 1 bit à 0 dans le premier octet, 64 dans les huit suivants, 5 avant le 1.
    assert_eq!(reader.read_unary().unwrap(), 70);
    assert_eq!(reader.remaining_bits(), 2);
    assert!(reader.read_unary().is_err());
}

#[test]
fn aligns_peeks_and_exposes_remaining_bytes() {
    let data = [0b1100_0000, 0xAB, 0xCD];
    let mut reader = BitReader::new(&data);
    reader.read_bits(2).unwrap();
    assert!(!reader.is_byte_aligned());
    assert!(reader.remaining_bytes().is_none());
    reader.align_to_byte();
    assert_eq!(reader.peek_bits(12), 0xABC);
    reader.consume(4).unwrap();
    assert_eq!(reader.read_bits(4).unwrap(), 0xB);
    assert_eq!(reader.remaining_bytes().unwrap(), &[0xCD]);
    // La consultation complète par des zéros au-delà de la fin.
    assert_eq!(reader.peek_bits(16), 0xCD00);
}

#[test]
fn matches_a_naive_reader_on_pseudo_random_widths() {
    let mut state = 0x1234_5678_u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let data: Vec<u8> = (0..4096).map(|_| next() as u8).collect();
    let bit = |position: usize| (data[position / 8] >> (7 - position % 8)) & 1;
    let mut reader = BitReader::new(&data);
    let mut position = 0;
    while position + 32 <= data.len() * 8 {
        let width = next() % 33;
        let mut expected = 0u32;
        for index in 0..width as usize {
            expected = (expected << 1) | u32::from(bit(position + index));
        }
        assert_eq!(reader.read_bits(width).unwrap(), expected);
        position += width as usize;
        assert_eq!(reader.position(), position);
    }
}

#[test]
fn rice_block_matches_unary_plus_remainder() {
    // Codes Rice écrits bit à bit, y compris des quotients plus longs que le cache.
    let values: Vec<i32> = (0..3000).map(|index: i32| {
        let magnitude = if index % 97 == 0 { 40_000 } else { (index * 37) % 300 };
        if index % 2 == 0 { magnitude } else { -magnitude - 1 }
    }).collect();
    for parameter in [0u32, 1, 4, 9, 14] {
        let mut bits = Vec::new();
        for &value in &values {
            let folded = ((value << 1) ^ (value >> 31)) as u32;
            let quotient = folded >> parameter;
            if quotient > 5000 { continue; }
            bits.extend(std::iter::repeat_n(0u8, quotient as usize));
            bits.push(1);
            for bit in (0..parameter).rev() {
                bits.push(((folded >> bit) & 1) as u8);
            }
        }
        let expected: Vec<i32> = values.iter().copied().filter(|&value| {
            (((value << 1) ^ (value >> 31)) as u32 >> parameter) <= 5000
        }).collect();
        let bytes: Vec<u8> = bits.chunks(8).map(|chunk| {
            chunk.iter().enumerate().fold(0u8, |byte, (index, &bit)| byte | (bit << (7 - index)))
        }).collect();
        let mut reader = BitReader::new(&bytes);
        let mut decoded = vec![0; expected.len()];
        reader.read_rice_signed(parameter, &mut decoded).unwrap();
        assert_eq!(decoded, expected, "paramètre {parameter}");
        assert_eq!(reader.position(), bits.len());
    }
}
