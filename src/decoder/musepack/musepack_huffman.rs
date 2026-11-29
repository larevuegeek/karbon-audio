//! Décodage des codes de Huffman de Musepack, d'après libmpcdec (BSD, voir
//! `musepack_tables.rs`) : les mots sont triés par valeur décroissante, alignés à gauche sur
//! 16 bits ; le code lu est le premier mot inférieur ou égal aux 16 prochains bits. Une table
//! de 256 entrées résout d'un coup les codes de 8 bits ou moins. Les tables canoniques (SV8)
//! donnent un rang dans une table de symboles.

use super::musepack_tables::*;
use crate::decoder::bit_reader::BitReader;
use std::io;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, Default)]
struct Entry {
    /// Longueur du code (0 : plus de 8 bits, parcours depuis `start`).
    length: u8,
    value: i8,
    start: u8,
}

pub(super) struct Huffman {
    codes: &'static [Code],
    symbols: Option<&'static [i8]>,
    lut: [Entry; 256],
}

impl Huffman {
    fn new(codes: &'static [Code], symbols: Option<&'static [i8]>) -> Self {
        let mut table = Self { codes, symbols, lut: [Entry::default(); 256] };
        for prefix in 0..256u32 {
            let low = table.find((prefix << 8) as u16);
            let high = table.find((prefix << 8 | 0xFF) as u16);
            let (_, length, _) = codes[low];
            table.lut[prefix as usize] = if length <= 8 {
                Entry { length, value: table.value(low, (prefix << 8) as u16) as i8, start: 0 }
            } else {
                Entry { length: 0, value: 0, start: high as u8 }
            };
        }
        table
    }

    /// Premier mot inférieur ou égal à `code`.
    fn find(&self, code: u16) -> usize {
        self.codes.iter().position(|&(word, _, _)| code >= word).unwrap_or(self.codes.len() - 1)
    }

    #[inline(always)]
    fn value(&self, index: usize, code: u16) -> i32 {
        let (_, length, value) = self.codes[index];
        match self.symbols {
            None => i32::from(value),
            Some(symbols) => {
                let rank = (i32::from(value) - i32::from(code >> (16 - u32::from(length)))) & 0xFF;
                i32::from(symbols.get(rank as usize).copied().unwrap_or(0))
            }
        }
    }

    #[inline(always)]
    pub(super) fn decode(&self, reader: &mut BitReader) -> io::Result<i32> {
        let code = reader.peek_bits(16) as u16;
        let entry = self.lut[usize::from(code >> 8)];
        if entry.length != 0 {
            reader.consume(u32::from(entry.length))?;
            return Ok(i32::from(entry.value));
        }
        let mut index = usize::from(entry.start);
        while index + 1 < self.codes.len() && code < self.codes[index].0 {
            index += 1;
        }
        reader.consume(u32::from(self.codes[index].1))?;
        Ok(self.value(index, code))
    }
}

/// Toutes les tables, construites une fois.
pub(super) struct Tables {
    pub sv7_header: Huffman,
    pub sv7_scfi: Huffman,
    pub sv7_dscf: Huffman,
    /// Résolutions 1 à 7, deux variantes chacune.
    pub sv7_quant: [[Huffman; 2]; 7],
    pub sv8_bands: Huffman,
    pub sv8_scfi: [Huffman; 2],
    pub sv8_dscf: [Huffman; 2],
    pub sv8_res: [Huffman; 2],
    pub sv8_q1: Huffman,
    /// Résolutions 2 à 8 (deux contextes ; 3 et 4 n'en ont qu'un, rangé en tête).
    pub sv8_quant: [[Huffman; 2]; 6],
    pub sv8_q9up: Huffman,
}

fn plain(codes: &'static [Code]) -> Huffman {
    Huffman::new(codes, None)
}

fn canonical(codes: &'static [Code], symbols: &'static [i8]) -> Huffman {
    Huffman::new(codes, Some(symbols))
}

pub(super) fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| Tables {
        sv7_header: plain(&HUFFHDR),
        sv7_scfi: plain(&HUFFSCFI),
        sv7_dscf: plain(&HUFFDSCF),
        sv7_quant: [
            [plain(&HUFFQ1[0]), plain(&HUFFQ1[1])],
            [plain(&HUFFQ2[0]), plain(&HUFFQ2[1])],
            [plain(&HUFFQ3[0]), plain(&HUFFQ3[1])],
            [plain(&HUFFQ4[0]), plain(&HUFFQ4[1])],
            [plain(&HUFFQ5[0]), plain(&HUFFQ5[1])],
            [plain(&HUFFQ6[0]), plain(&HUFFQ6[1])],
            [plain(&HUFFQ7[0]), plain(&HUFFQ7[1])],
        ],
        sv8_bands: canonical(&BANDS, &SYM_BANDS),
        sv8_scfi: [canonical(&SCFI_1, &SYM_SCFI_1), canonical(&SCFI_2, &SYM_SCFI_2)],
        sv8_dscf: [canonical(&DSCF_1, &SYM_DSCF_1), canonical(&DSCF_2, &SYM_DSCF_2)],
        sv8_res: [canonical(&RES_1, &SYM_RES_1), canonical(&RES_2, &SYM_RES_2)],
        sv8_q1: canonical(&Q1, &SYM_Q1),
        sv8_quant: [
            [canonical(&Q2_1, &SYM_Q2_1), canonical(&Q2_2, &SYM_Q2_2)],
            [canonical(&Q3, &SYM_Q3), canonical(&Q4, &SYM_Q4)],
            [canonical(&Q5_1, &SYM_Q5_1), canonical(&Q5_2, &SYM_Q5_2)],
            [canonical(&Q6_1, &SYM_Q6_1), canonical(&Q6_2, &SYM_Q6_2)],
            [canonical(&Q7_1, &SYM_Q7_1), canonical(&Q7_2, &SYM_Q7_2)],
            [canonical(&Q8_1, &SYM_Q8_1), canonical(&Q8_2, &SYM_Q8_2)],
        ],
        sv8_q9up: canonical(&Q9UP, &SYM_Q9UP),
    })
}
