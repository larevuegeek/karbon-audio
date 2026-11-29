//! Décodage Huffman AAC par tables : un premier niveau indexé par les prochains bits, puis une
//! sous-table pour les mots plus longs. Les valeurs spectrales sont déjà dépaquetées dans
//! l'entrée : aucune division ni seconde recherche par mot de code.

use super::aac_huffman_tables::*;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;
use std::sync::OnceLock;

/// Entrée : bits 0-4 longueur (ou largeur de sous-table), bit 5 sous-table, bits 8-31 valeur
/// (ou position de la sous-table).
const SUBTABLE: u32 = 0x20;

pub(crate) struct Codebook {
    table: Vec<u32>,
    root_bits: u32,
}

impl Codebook {
    /// `words` : `(longueur << 24) | code` par symbole ; `payload` : valeur rendue (24 bits).
    fn build(words: &[u32], root_limit: u32, payload: impl Fn(usize) -> u32) -> Self {
        let max_length = words.iter().map(|word| word >> 24).max().unwrap_or(1);
        let root_bits = max_length.min(root_limit);
        let mut table = vec![0u32; 1 << root_bits];
        // Largeur de sous-table par préfixe : le plus long mot partageant ce préfixe.
        let mut widths = vec![0u32; 1 << root_bits];
        for &word in words {
            let (length, code) = (word >> 24, word & 0xFF_FFFF);
            if length > root_bits {
                let prefix = (code >> (length - root_bits)) as usize;
                widths[prefix] = widths[prefix].max(length - root_bits);
            }
        }
        for (prefix, &width) in widths.iter().enumerate() {
            if width > 0 {
                let offset = table.len() as u32;
                table.resize(table.len() + (1 << width), 0);
                table[prefix] = (offset << 8) | SUBTABLE | width;
            }
        }
        for (symbol, &word) in words.iter().enumerate() {
            let (length, code) = (word >> 24, word & 0xFF_FFFF);
            let value = payload(symbol) << 8;
            if length <= root_bits {
                let first = (code << (root_bits - length)) as usize;
                table[first..first + (1 << (root_bits - length))].fill(value | length);
            } else {
                let prefix = (code >> (length - root_bits)) as usize;
                let entry = table[prefix];
                let width = entry & 0x1F;
                let rest = length - root_bits;
                let suffix = code & ((1 << rest) - 1);
                let first = (entry >> 8) as usize + (suffix << (width - rest)) as usize;
                table[first..first + (1 << (width - rest))].fill(value | rest);
            }
        }
        Self { table, root_bits }
    }

    /// Lit un mot de code et rend sa valeur.
    #[inline(always)]
    pub(crate) fn decode(&self, reader: &mut BitReader<'_>) -> io::Result<u32> {
        let mut entry = self.entry(reader.peek_bits(self.root_bits) as usize);
        if entry & SUBTABLE != 0 {
            reader.consume(self.root_bits)?;
            let width = entry & 0x1F;
            entry = self.entry((entry >> 8) as usize + reader.peek_bits(width) as usize);
        }
        let length = entry & 0x1F;
        if length == 0 {
            return Err(invalid_data("Mot de code Huffman AAC invalide"));
        }
        reader.consume(length)?;
        Ok(entry >> 8)
    }

    /// Décode le mot de code en tête d'une fenêtre de 32 bits alignée à gauche.
    /// Rend la valeur et la longueur du mot (0 : mot invalide).
    #[inline(always)]
    pub(crate) fn lookup(&self, window: u32) -> (u32, u32) {
        let mut entry = self.entry((window >> (32 - self.root_bits)) as usize);
        let mut length = 0;
        if entry & SUBTABLE != 0 {
            let width = entry & 0x1F;
            let index = (window << self.root_bits) >> (32 - width);
            entry = self.entry((entry >> 8) as usize + index as usize);
            length = self.root_bits;
        }
        let tail = entry & 0x1F;
        if tail == 0 {
            return (0, 0);
        }
        (entry >> 8, length + tail)
    }

    #[inline(always)]
    fn entry(&self, index: usize) -> u32 {
        self.table.get(index).copied().unwrap_or(0)
    }
}

/// Livres de codes : facteurs d'échelle et 11 livres spectraux (index 1 à 11).
pub(crate) struct Codebooks {
    pub scalefactor: Codebook,
    pub spectrum: [Codebook; 11],
}

/// Valeur spectrale dépaquetée : quatre champs de 5 bits (complément à deux pour les livres
/// signés, amplitude sinon) et, bits 20-22, le nombre de valeurs non nulles.
#[inline(always)]
pub(crate) fn field(packed: u32, index: u32) -> i32 {
    (((packed >> (5 * index)) & 0x1F) as i32) << 27 >> 27
}

#[inline(always)]
pub(crate) fn magnitude(packed: u32, index: u32) -> u32 {
    (packed >> (5 * index)) & 0x1F
}

#[inline(always)]
pub(crate) fn nonzero(packed: u32) -> u32 {
    (packed >> 20) & 0x7
}

fn pack(values: &[i32]) -> u32 {
    let mut packed = 0;
    let mut count = 0;
    for (index, &value) in values.iter().enumerate() {
        packed |= ((value as u32) & 0x1F) << (5 * index);
        count += u32::from(value != 0);
    }
    packed | (count << 20)
}

/// Dépaquetage normatif de l'index d'un livre spectral (ISO/IEC 14496-3, 4.6.3.3).
fn spectral_payload(book: usize, index: usize) -> u32 {
    let index = index as i32;
    match book {
        1 | 2 => pack(&[index / 27 - 1, index / 9 % 3 - 1, index / 3 % 3 - 1, index % 3 - 1]),
        3 | 4 => pack(&[index / 27, index / 9 % 3, index / 3 % 3, index % 3]),
        5 | 6 => pack(&[index / 9 - 4, index % 9 - 4]),
        7 | 8 => pack(&[index / 8, index % 8]),
        9 | 10 => pack(&[index / 13, index % 13]),
        _ => pack(&[index / 17, index % 17]),
    }
}

pub(crate) fn codebooks() -> &'static Codebooks {
    static BOOKS: OnceLock<Codebooks> = OnceLock::new();
    BOOKS.get_or_init(|| {
        let words: [&[u32]; 11] = [
            &SPECTRUM_1,
            &SPECTRUM_2,
            &SPECTRUM_3,
            &SPECTRUM_4,
            &SPECTRUM_5,
            &SPECTRUM_6,
            &SPECTRUM_7,
            &SPECTRUM_8,
            &SPECTRUM_9,
            &SPECTRUM_10,
            &SPECTRUM_11,
        ];
        Codebooks {
            scalefactor: Codebook::build(&SCALEFACTOR, 9, |index| index as u32),
            spectrum: std::array::from_fn(|book| {
                Codebook::build(words[book], 9, |index| spectral_payload(book + 1, index))
            }),
        }
    })
}

#[cfg(test)]
#[path = "aac_huffman_tests.rs"]
mod tests;
