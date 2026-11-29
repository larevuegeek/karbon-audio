use super::*;

#[test]
fn splits_block_codes_like_the_example_of_the_standard() {
    // C.3.2 : le code 64 à 3 niveaux donne (0, −1, 0, +1).
    let mut values = [9; 4];
    assert!(split_block::<3>(64, &mut values));
    assert_eq!(values, [0, -1, 0, 1]);
    // 25 niveaux : chiffres extrêmes, puis code hors plage (25^4).
    assert!(split_block::<25>(24 + 24 * 25, &mut values));
    assert_eq!(values, [12, 12, -12, -12]);
    assert!(!split_block::<25>(390_625, &mut values));
}

#[test]
fn rounds_and_bounds_like_24_bit_fixed_point() {
    assert_eq!(round_shift(5, 1), 3);
    assert_eq!(round_shift(-5, 1), -2);
    assert_eq!(round_shift(7, 0), 7);
    assert_eq!(clip(1 << 40), (1 << 23) - 1);
    assert_eq!(clip(-(1 << 40)), -(1 << 23));
    assert_eq!(joint_scale(64), 131_072);
}

#[test]
fn looks_up_scale_factors_with_reserved_indexes_as_zero() {
    assert_eq!(scale_factor(5, 0).unwrap(), 1);
    assert_eq!(scale_factor(5, 62).unwrap(), 8_317_638);
    assert_eq!(scale_factor(5, 63).unwrap(), 0);
    assert!(scale_factor(5, 64).is_err());
    assert!(scale_factor(0, -1).is_err());
    assert_eq!(scale_factor(6, 124).unwrap(), 8_317_638);
    assert_eq!(scale_factor(6, 127).unwrap(), 0);
    assert!(scale_factor(6, 128).is_err());
}

#[test]
fn extracts_raw_block_and_huffman_quantization_indexes() {
    let books = &*HUFFMAN_BOOKS;
    let mut coding = ChannelCoding::default();
    let mut values = [0; BLOCKS_PER_SUBSUBFRAME];
    // ABITS 11 : huit entiers signés de 8 bits.
    let data = [0x7F, 0x80, 0xFF, 0x01, 0, 0, 0, 0];
    let mut reader = BitReader::new(&data);
    assert!(!extract_audio(&mut reader, books, &coding, 11, &mut values).unwrap());
    assert_eq!(values, [127, -128, -1, 1, 0, 0, 0, 0]);
    // ABITS 1, SEL 1 : deux codes en bloc de 7 bits (64 puis 0 → −1, −1, −1, −1).
    coding.select[0] = 1;
    let data = [0b1000_0000, 0];
    let mut reader = BitReader::new(&data);
    assert!(!extract_audio(&mut reader, books, &coding, 1, &mut values).unwrap());
    assert_eq!(values, [0, -1, 0, 1, -1, -1, -1, -1]);
    // ABITS 1, SEL 0 : code de Huffman A3 (0 → 0, 10 → 1, 11 → −1).
    coding.select[0] = 0;
    let data = [0b0101_1000, 0b0000_0000];
    let mut reader = BitReader::new(&data);
    assert!(extract_audio(&mut reader, books, &coding, 1, &mut values).unwrap());
    assert_eq!(values, [0, 1, -1, 0, 0, 0, 0, 0]);
    // Données épuisées : erreur, pas de lecture au-delà.
    let mut reader = BitReader::new(&[0xFF]);
    assert!(extract_audio(&mut reader, books, &coding, 20, &mut values).is_err());
}

#[test]
fn integer_joint_scales_follow_the_normative_table() {
    use super::super::dts_qmf_fixed_tables::JOINT_SCALE_Q17;
    use super::super::dts_tables::JOINT_SCALE;
    // D.3 ne publie que 6 chiffres significatifs ; les entiers Q17 du décodeur de référence
    // s'en écartent de moins de 2·10⁻⁴.
    for (&integer, &value) in JOINT_SCALE_Q17.iter().zip(&JOINT_SCALE) {
        let expected = f64::from(value) * 131_072.0;
        assert!((f64::from(integer) - expected).abs() <= 2e-4 * expected + 0.5);
    }
}
