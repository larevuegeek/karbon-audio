use super::*;
use crate::decoder::dts::dts_huffman_tables::{A3, D65, D129, SA129};

/// Concatène les codes MSB en tête, complétés par des zéros jusqu'à l'octet.
fn encode(entries: &[(u8, u16)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut cache = 0u64;
    let mut bits = 0;
    for &(length, code) in entries {
        cache = (cache << length) | u64::from(code);
        bits += u32::from(length);
        while bits >= 8 {
            bits -= 8;
            bytes.push((cache >> bits) as u8);
        }
    }
    if bits > 0 {
        bytes.push((cache << (8 - bits)) as u8);
    }
    bytes
}

fn all_books() -> Vec<Codebook> {
    let mut books: Vec<Codebook> = Vec::new();
    books.extend(TRANSITION_MODE);
    books.extend(BIT_ALLOCATION);
    books.extend(SCALE_FACTOR);
    for group in QUANT_INDEX {
        books.extend(group.iter().copied());
    }
    books
}

#[test]
fn every_codebook_is_a_complete_prefix_code_decoded_back_to_its_values() {
    for book in all_books() {
        let kraft: f64 = book
            .iter()
            .map(|&(_, length, _)| 0.5f64.powi(i32::from(length)))
            .sum();
        assert!((kraft - 1.0).abs() < 1e-12);
        let table = HuffmanTable::new(book);
        // Codes dans l'ordre de la table puis en ordre inverse : chaque position du cache.
        let order: Vec<_> = book.iter().chain(book.iter().rev()).collect();
        let data = encode(
            &order
                .iter()
                .map(|&&(_, length, code)| (length, code))
                .collect::<Vec<_>>(),
        );
        let mut reader = BitReader::new(&data);
        for &&(value, _, _) in &order {
            assert_eq!(table.decode(&mut reader).unwrap(), i32::from(value));
        }
    }
}

#[test]
fn applies_the_errata_of_the_65_and_129_level_tables() {
    let levels = |book: Codebook| {
        let mut levels: Vec<i8> = book.iter().map(|&(value, _, _)| value).collect();
        levels.sort();
        levels
    };
    assert_eq!(levels(D65), (-32..=32).collect::<Vec<i8>>());
    assert_eq!(levels(D129), (-64..=64).collect::<Vec<i8>>());
    assert_eq!(levels(SA129), (-64..=64).collect::<Vec<i8>>());
    assert!(D65.contains(&(-32, 15, 28848)) && D65.contains(&(31, 15, 28851)));
    assert!(D129.contains(&(-37, 11, 1581)));
}

#[test]
fn reports_the_end_of_data_instead_of_reading_past_it() {
    let table = HuffmanTable::new(A3);
    // « 1 » seul : préfixe d'un code de 2 bits, données épuisées.
    let data = [0b0000_0001u8];
    let mut reader = BitReader::new(&data);
    reader.read_bits(7).unwrap();
    assert!(table.decode(&mut reader).is_err());
}
