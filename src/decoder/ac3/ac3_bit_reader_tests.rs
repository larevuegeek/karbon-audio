use super::*;

#[test]
fn reads_across_bytes_and_pads_with_zeros_past_the_end() {
    let data = [0b1011_0010, 0b0111_1111, 0x80];
    let mut reader = Ac3BitReader::new(&data);
    assert_eq!(reader.bits(0), 0);
    assert_eq!(reader.bits(3), 0b101);
    assert_eq!(reader.signed(5), 0b10010 - 32);
    assert_eq!(reader.bits(9), 0b0111_1111_1);
    assert!(!reader.overrun());
    assert_eq!(reader.bits(16), 0);
    assert!(reader.overrun());
    reader.skip(usize::MAX);
    assert_eq!(reader.bits(32), 0);
}
