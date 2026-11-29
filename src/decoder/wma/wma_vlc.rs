//! Décodage des codes de longueur variable WMA par tables à plusieurs niveaux : la première
//! table est indexée par les `root` prochains bits, les mots plus longs passent par des
//! sous-tables. Mots de 32 bits au plus.

use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Entrée : bits 0-5 longueur (ou largeur de sous-table), bit 6 sous-table, bits 8-31 valeur
/// (ou position de la sous-table).
const SUBTABLE: u32 = 0x40;
const LENGTH_MASK: u32 = 0x3F;

#[derive(Debug)]
pub(crate) struct Vlc {
    table: Vec<u32>,
    root: u32,
}

/// Mot de code : valeur binaire, longueur, symbole rendu.
#[derive(Debug, Clone, Copy)]
struct Word {
    code: u32,
    length: u32,
    symbol: u32,
}

impl Vlc {
    /// Codes explicites ; le symbole d'un mot est son index. Mots de longueur nulle ignorés.
    pub(crate) fn from_codes(codes: &[u32], lengths: &[u8], root: u32) -> Self {
        let words: Vec<Word> = codes
            .iter()
            .zip(lengths)
            .enumerate()
            .filter(|(_, (_, length))| **length > 0)
            .map(|(symbol, (&code, &length))| Word {
                code,
                length: u32::from(length),
                symbol: symbol as u32,
            })
            .collect();
        Self::build(&words, root)
    }

    /// Codes canoniques attribués dans l'ordre de la liste (codes croissants, chaque mot
    /// suivant directement le précédent) : `(symbole, longueur)`.
    pub(crate) fn from_lengths(entries: &[(u32, u8)], root: u32) -> Self {
        let mut next: u64 = 0;
        let mut words = Vec::with_capacity(entries.len());
        for &(symbol, length) in entries {
            let length = u32::from(length);
            if length == 0 || length > 32 {
                continue;
            }
            words.push(Word {
                code: (next >> (32 - length)) as u32,
                length,
                symbol,
            });
            next += 1u64 << (32 - length);
        }
        Self::build(&words, root)
    }

    fn build(words: &[Word], root: u32) -> Self {
        let max_length = words.iter().map(|word| word.length).max().unwrap_or(1);
        let root = root.min(max_length).max(1);
        let mut table = vec![0u32; 1 << root];
        fill(&mut table, 0, root, 0, words);
        Self { table, root }
    }

    /// Lit un mot et rend son symbole.
    #[inline(always)]
    pub(crate) fn decode(&self, reader: &mut BitReader<'_>) -> io::Result<u32> {
        let mut entry = self.entry(reader.peek_bits(self.root) as usize);
        if entry & SUBTABLE != 0 {
            reader.consume(self.root)?;
            loop {
                let width = entry & LENGTH_MASK;
                entry = self.entry((entry >> 8) as usize + reader.peek_bits(width) as usize);
                if entry & SUBTABLE == 0 {
                    break;
                }
                reader.consume(width)?;
            }
        }
        let length = entry & LENGTH_MASK;
        if length == 0 {
            return Err(invalid_data("Code WMA invalide"));
        }
        reader.consume(length)?;
        Ok(entry >> 8)
    }

    /// Mot entièrement résolu par la première table, en tête d'une fenêtre de 32 bits alignée
    /// à gauche : (symbole, longueur) ; `None` pour un mot long ou invalide.
    #[inline(always)]
    pub(crate) fn lookup(&self, window: u32) -> Option<(u32, u32)> {
        let entry = self.entry((window >> (32 - self.root)) as usize);
        let length = entry & LENGTH_MASK;
        (entry & SUBTABLE == 0 && length != 0).then_some((entry >> 8, length))
    }

    #[inline(always)]
    fn entry(&self, index: usize) -> u32 {
        self.table.get(index).copied().unwrap_or(0)
    }
}

/// Remplit la table de `width` bits placée à `offset`, pour les mots dont les `prefix` premiers
/// bits ont déjà été consommés.
fn fill(table: &mut Vec<u32>, offset: usize, width: u32, prefix: u32, words: &[Word]) {
    let mut groups: Vec<Vec<Word>> = Vec::new();
    let mut group_index = vec![usize::MAX; 1 << width];
    for word in words {
        let rest = word.length - prefix;
        // Bits du mot après le préfixe, alignés à gauche sur `rest` bits.
        let tail = if rest == 32 { word.code } else { word.code & ((1u32 << rest) - 1) };
        if rest <= width {
            let first = (tail << (width - rest)) as usize;
            let count = 1usize << (width - rest);
            table[offset + first..offset + first + count].fill((word.symbol << 8) | rest);
        } else {
            let slot = (tail >> (rest - width)) as usize;
            if group_index[slot] == usize::MAX {
                group_index[slot] = groups.len();
                groups.push(Vec::new());
            }
            groups[group_index[slot]].push(*word);
        }
    }
    for (slot, &group) in group_index.iter().enumerate() {
        if group == usize::MAX {
            continue;
        }
        let words = &groups[group];
        let longest = words.iter().map(|word| word.length).max().unwrap_or(0);
        let sub_width = (longest - prefix - width).min(10);
        let sub_offset = table.len();
        table.resize(sub_offset + (1 << sub_width), 0);
        table[offset + slot] = ((sub_offset as u32) << 8) | SUBTABLE | sub_width;
        fill(table, sub_offset, sub_width, prefix + width, words);
    }
}

#[cfg(test)]
#[path = "wma_vlc_tests.rs"]
mod tests;
