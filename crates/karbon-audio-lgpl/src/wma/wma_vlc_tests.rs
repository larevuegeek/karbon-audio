use super::super::wma_tables::*;
use super::*;

/// Écriture MSB-first de mots de code.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    bits: usize,
}

impl Writer {
    fn put(&mut self, code: u32, length: u32) {
        for bit in (0..length).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if (code >> bit) & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
    }
}

/// Chaque mot des tables de coefficients (jusqu'à 22 bits, trois niveaux) se relit à l'identique.
#[test]
fn decodes_every_coefficient_code() {
    let tables: [(&[u32], &[u8]); 6] = [
        (&COEF0_CODES, &COEF0_BITS),
        (&COEF1_CODES, &COEF1_BITS),
        (&COEF2_CODES, &COEF2_BITS),
        (&COEF3_CODES, &COEF3_BITS),
        (&COEF4_CODES, &COEF4_BITS),
        (&COEF5_CODES, &COEF5_BITS),
    ];
    for (codes, lengths) in tables {
        let vlc = Vlc::from_codes(codes, lengths, 9);
        let mut writer = Writer::default();
        // Ordre inverse : chaque mot est suivi d'un autre, jamais du seul remplissage.
        for symbol in (0..codes.len()).rev() {
            writer.put(codes[symbol], u32::from(lengths[symbol]));
        }
        let mut reader = BitReader::new(&writer.bytes);
        for symbol in (0..codes.len()).rev() {
            assert_eq!(vlc.decode(&mut reader).unwrap(), symbol as u32);
        }
    }
}

#[test]
fn assigns_canonical_codes_in_list_order() {
    // Longueurs 2, 3, 3, 1 : codes 00, 010, 011, 1 (attribués dans l'ordre de la liste).
    let vlc = Vlc::from_lengths(&[(7, 2), (8, 3), (9, 3), (10, 1)], 2);
    let mut writer = Writer::default();
    for (code, length) in [(0b1, 1), (0b011, 3), (0b00, 2), (0b010, 3)] {
        writer.put(code, length);
    }
    let mut reader = BitReader::new(&writer.bytes);
    let symbols: Vec<u32> = (0..4).map(|_| vlc.decode(&mut reader).unwrap()).collect();
    assert_eq!(symbols, [10, 9, 7, 8]);
    // Les gains des bandes de bruit forment un code complet.
    let entries: Vec<(u32, u8)> = HGAIN_LENGTHS.iter().map(|&(symbol, length)| (u32::from(symbol), length)).collect();
    let kraft: f64 = entries.iter().map(|&(_, length)| 0.5f64.powi(i32::from(length))).sum();
    assert!((kraft - 1.0).abs() < 1e-12);
}

#[test]
fn rejects_unassigned_codes() {
    // Code incomplet : 1 seul mot « 0 » ; « 1... » est invalide.
    let vlc = Vlc::from_codes(&[0], &[1], 9);
    let mut reader = BitReader::new(&[0xFF]);
    assert!(vlc.decode(&mut reader).is_err());
    assert!(vlc.lookup(0xFFFF_FFFF).is_none());
    assert_eq!(vlc.lookup(0), Some((0, 1)));
}
