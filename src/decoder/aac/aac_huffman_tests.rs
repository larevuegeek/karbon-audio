use super::*;

/// Écrit des mots de code bout à bout, MSB en tête.
fn encode(words: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let (mut accumulator, mut bits) = (0u64, 0u32);
    for &word in words {
        let (length, code) = (word >> 24, u64::from(word & 0xFF_FFFF));
        accumulator = (accumulator << length) | code;
        bits += length;
        while bits >= 8 {
            bytes.push((accumulator >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    if bits > 0 {
        bytes.push((accumulator << (8 - bits)) as u8);
    }
    bytes
}

#[test]
fn normative_codes_are_complete_prefix_codes() {
    let books: [&[u32]; 12] = [
        &SCALEFACTOR, &SPECTRUM_1, &SPECTRUM_2, &SPECTRUM_3, &SPECTRUM_4, &SPECTRUM_5, &SPECTRUM_6,
        &SPECTRUM_7, &SPECTRUM_8, &SPECTRUM_9, &SPECTRUM_10, &SPECTRUM_11,
    ];
    for words in books {
        // Somme de Kraft exacte : 2^-l en unités de 2^-24.
        let kraft: u64 = words.iter().map(|word| 1u64 << (24 - (word >> 24))).sum();
        assert_eq!(kraft, 1 << 24);
    }
}

#[test]
fn every_codeword_decodes_to_its_symbol() {
    let books = codebooks();
    let bytes = encode(&SCALEFACTOR);
    let mut reader = BitReader::new(&bytes);
    for index in 0..SCALEFACTOR.len() {
        assert_eq!(books.scalefactor.decode(&mut reader).unwrap(), index as u32);
    }
    let tables: [&[u32]; 11] = [
        &SPECTRUM_1, &SPECTRUM_2, &SPECTRUM_3, &SPECTRUM_4, &SPECTRUM_5, &SPECTRUM_6, &SPECTRUM_7,
        &SPECTRUM_8, &SPECTRUM_9, &SPECTRUM_10, &SPECTRUM_11,
    ];
    for (book, words) in tables.iter().enumerate() {
        let bytes = encode(words);
        let mut reader = BitReader::new(&bytes);
        for index in 0..words.len() {
            let packed = books.spectrum[book].decode(&mut reader).unwrap();
            assert_eq!(packed, spectral_payload(book + 1, index), "livre {} index {index}", book + 1);
        }
    }
}

#[test]
fn unpacks_signed_and_unsigned_values() {
    // Livre 1, index 0 : (-1, -1, -1, -1) ; livre 11, index 16 × 17 + 3 : (16, 3).
    let packed = spectral_payload(1, 0);
    assert_eq!((0..4).map(|index| field(packed, index)).collect::<Vec<_>>(), [-1, -1, -1, -1]);
    assert_eq!(nonzero(packed), 4);
    let packed = spectral_payload(11, 16 * 17 + 3);
    assert_eq!((magnitude(packed, 0), magnitude(packed, 1), nonzero(packed)), (16, 3, 2));
    let packed = spectral_payload(5, 0);
    assert_eq!((field(packed, 0), field(packed, 1)), (-4, -4));
}

#[test]
fn truncated_codeword_is_an_error() {
    let books = codebooks();
    // Premier mot du livre des facteurs : 18 bits, tronqué à 8.
    let mut reader = BitReader::new(&[0xFF]);
    assert!(books.scalefactor.decode(&mut reader).is_err());
}
