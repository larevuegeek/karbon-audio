use super::*;

fn decode(index: u8, code: &str) -> (u8, u8) {
    let window = u64::from_str_radix(code, 2).unwrap() << (64 - code.len());
    let code = lookup(codebook(index), window);
    (code.value, code.length)
}

#[test]
fn codes_have_the_expected_shape() {
    assert_eq!(decode(1, "100"), (7, 3));
    assert_eq!(decode(1, "111"), (10, 3));
    assert_eq!(decode(1, "001"), (6, 3));
    assert_eq!(decode(1, "011"), (11, 3));
    assert_eq!(decode(1, "010000001"), (17, 9));
    assert_eq!(decode(2, "11"), (8, 2));
    assert_eq!(decode(2, "000000001"), (0, 9));
    assert_eq!(decode(3, "1"), (7, 1));
    assert_eq!(decode(3, "0101"), (9, 4));
    assert!(!lookup(codebook(3), 0).is_valid());
    assert!(!lookup(codebook(1), 1 << 62).is_valid());
}
