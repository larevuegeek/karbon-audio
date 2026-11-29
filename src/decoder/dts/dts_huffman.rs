//! Décodage des codes de Huffman du Core par tables de recherche à deux niveaux : une table
//! racine de `ROOT_BITS` bits, puis une sous-table par préfixe des codes plus longs (16 bits au
//! plus). Les tables sont construites une fois, au premier usage.

use super::dts_huffman_tables::{
    BIT_ALLOCATION, Codebook, QUANT_INDEX, SCALE_FACTOR, TRANSITION_MODE,
};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;
use std::sync::LazyLock;

const ROOT_BITS: u32 = 9;
const MAX_BITS: u32 = 16;
/// Entrée renvoyant vers une sous-table : décalage (bits 0 à 15) et largeur (bits 16 à 19).
const SUBTABLE: u32 = 1 << 31;

/// Feuille : longueur totale (bits 0 à 7, 0 = code absent) et valeur signée (bits 8 à 23).
fn leaf(length: u32, value: i32) -> u32 {
    length | ((value as u32 & 0xFFFF) << 8)
}

pub(super) struct HuffmanTable {
    entries: Vec<u32>,
}

impl HuffmanTable {
    fn new(book: Codebook) -> Self {
        let root = 1usize << ROOT_BITS;
        let mut entries = vec![0u32; root];
        // Largeur de sous-table nécessaire pour chaque préfixe racine.
        let mut widths = vec![0u32; root];
        for &(_, length, code) in book {
            let length = u32::from(length);
            if length > ROOT_BITS {
                let prefix = (u32::from(code) >> (length - ROOT_BITS)) as usize;
                widths[prefix] = widths[prefix].max(length - ROOT_BITS);
            }
        }
        for (prefix, &width) in widths.iter().enumerate() {
            if width > 0 {
                entries[prefix] = SUBTABLE | entries.len() as u32 | (width << 16);
                entries.resize(entries.len() + (1 << width), 0);
            }
        }
        for &(value, length, code) in book {
            let length = u32::from(length);
            let code = u32::from(code);
            if length <= ROOT_BITS {
                let first = (code << (ROOT_BITS - length)) as usize;
                let count = 1usize << (ROOT_BITS - length);
                entries[first..first + count].fill(leaf(length, i32::from(value)));
            } else {
                let prefix = (code >> (length - ROOT_BITS)) as usize;
                let pointer = entries[prefix];
                let base = (pointer & 0xFFFF) as usize;
                let width = (pointer >> 16) & 0xF;
                let rest = length - ROOT_BITS;
                let low = code & ((1 << rest) - 1);
                let first = base + (low << (width - rest)) as usize;
                let count = 1usize << (width - rest);
                entries[first..first + count].fill(leaf(length, i32::from(value)));
            }
        }
        Self { entries }
    }

    /// Lit un code et renvoie sa valeur.
    #[inline]
    pub(super) fn decode(&self, reader: &mut BitReader) -> io::Result<i32> {
        let window = reader.peek_bits(MAX_BITS);
        let mut entry = self.entries[(window >> (MAX_BITS - ROOT_BITS)) as usize];
        if entry & SUBTABLE != 0 {
            let width = (entry >> 16) & 0xF;
            let index = (window >> (MAX_BITS - ROOT_BITS - width)) & ((1 << width) - 1);
            entry = self.entries[(entry & 0xFFFF) as usize + index as usize];
        }
        let length = entry & 0xFF;
        if length == 0 {
            return Err(invalid_data("Code de Huffman DTS invalide"));
        }
        reader.consume(length)?;
        Ok(((entry >> 8) as u16) as i16 as i32)
    }
}

pub(super) struct HuffmanBooks {
    pub transition_mode: Vec<HuffmanTable>,
    pub bit_allocation: Vec<HuffmanTable>,
    pub scale_factor: Vec<HuffmanTable>,
    /// Par ABITS − 1 (0 à 9), puis par SEL.
    pub quant_index: Vec<Vec<HuffmanTable>>,
}

pub(super) static HUFFMAN_BOOKS: LazyLock<HuffmanBooks> = LazyLock::new(|| HuffmanBooks {
    transition_mode: TRANSITION_MODE
        .iter()
        .map(|book| HuffmanTable::new(book))
        .collect(),
    bit_allocation: BIT_ALLOCATION
        .iter()
        .map(|book| HuffmanTable::new(book))
        .collect(),
    scale_factor: SCALE_FACTOR
        .iter()
        .map(|book| HuffmanTable::new(book))
        .collect(),
    quant_index: QUANT_INDEX
        .iter()
        .map(|group| group.iter().map(|book| HuffmanTable::new(book)).collect())
        .collect(),
});

#[cfg(test)]
#[path = "dts_huffman_tests.rs"]
mod tests;
