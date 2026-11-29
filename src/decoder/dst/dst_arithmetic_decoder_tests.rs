use super::*;

#[test]
fn skips_the_first_data_bit_and_reads_zeros_past_the_end() {
    // Décalage de 3 bits, bit ignoré, puis 12 bits de code : 1010 1010 1010.
    let data = [0b1110_1010, 0b1010_1010, 0b1000_0000];
    let decoder = DstArithmeticDecoder::new(&data, 3);
    assert_eq!(decoder.code, 0b1010_1010_1010);
    // Données vides : code nul, décodage sans fin ni panique.
    let mut empty = DstArithmeticDecoder::new(&[], 0);
    assert_eq!(empty.code, 0);
    for probability in 1..=128 {
        assert!(empty.decode(probability));
    }
    // Position au-delà des données.
    let mut beyond = DstArithmeticDecoder::new(&data, 1000);
    assert_eq!(beyond.code, 0);
    assert!(beyond.decode(64));
}

#[test]
fn keeps_its_registers_in_range_on_arbitrary_input() {
    let mut state = 0x1234_5678_9ABC_DEF1u64;
    let data: Vec<u8> = (0..4096)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    let mut decoder = DstArithmeticDecoder::new(&data, 0);
    for index in 0..100_000u32 {
        decoder.decode(index % 128 + 1);
        assert!((2048..4096).contains(&decoder.range));
    }
}
