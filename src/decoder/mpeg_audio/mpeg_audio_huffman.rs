//! Décodage des codes de Huffman de la couche III par tables de recherche à plusieurs niveaux
//! (voir `mpeg_audio_huffman_tables` pour le format des entrées).
//!
//! Lecteur dédié, sans `Result` à chaque bit : le cache de 64 bits est rechargé par mots de
//! 32 bits, complétés par des zéros au-delà des données. Les bits consommés sont comptés et
//! l'appelant vérifie, une fois la zone lue, qu'aucun n'a dépassé la fin du réservoir.

pub(super) use super::mpeg_audio_huffman_tables::{
    BIG_VALUE_TABLES, HuffmanTable, LINBITS, QUAD_TABLES,
};
use crate::decoder::invalid_data;
use std::io;
use std::sync::LazyLock;

/// Largeur des tables combinées : code et bits de signe lus d'une seule consultation.
pub(super) const FUSED_BITS: u32 = 11;
/// Entrée combinée à compléter par le décodage pas à pas (code long ou invalide).
pub(super) const FUSED_SLOW: u16 = 0x8000;
/// Code lu, mais x ou y vaut 15 dans une table à échappement : bits d'échappement et signes
/// restent à lire.
pub(super) const FUSED_ESCAPE: u16 = 0x4000;

/// Tables combinées des grandes valeurs : pour chaque motif de `FUSED_BITS` bits, x (bits 0
/// à 3), y (4 à 7), signe de x (8), signe de y (9) et nombre de bits consommés (10 à 13).
/// Table combinée : une entrée par motif de `FUSED_BITS` bits.
pub(super) type FusedTable = [u16; 1 << FUSED_BITS];

pub(super) struct FusedPairs {
    tables: Vec<Box<FusedTable>>,
    /// Table de chaque `table_select` (les tables 16 à 23 et 24 à 31 partagent un arbre).
    index: [Option<usize>; 32],
}

impl FusedPairs {
    #[inline]
    pub(super) fn get(&self, select: usize) -> Option<&FusedTable> {
        self.index[select].map(|index| &*self.tables[index])
    }
}

pub(super) static FUSED_PAIRS: LazyLock<FusedPairs> = LazyLock::new(|| {
    let mut tables = Vec::new();
    let mut keys: Vec<(*const u16, bool)> = Vec::new();
    let mut index = [None; 32];
    for (select, (table, linbits)) in BIG_VALUE_TABLES.iter().zip(LINBITS).enumerate() {
        let Some(table) = table else { continue };
        let key = (table.lookup.as_ptr(), linbits > 0);
        index[select] = Some(match keys.iter().position(|&known| known == key) {
            Some(position) => position,
            None => {
                keys.push(key);
                tables.push(build_fused(table, linbits, false));
                tables.len() - 1
            }
        });
    }
    FusedPairs { tables, index }
});

/// Tables combinées des quadruplets : valeurs non nulles v, w, x, y (bits 0 à 3, v en bit 3),
/// leurs signes (bits 4 à 7, même ordre) et nombre de bits consommés (10 à 13).
pub(super) static FUSED_QUADS: LazyLock<[Box<FusedTable>; 2]> = LazyLock::new(|| {
    [
        build_fused(&QUAD_TABLES[0], 0, true),
        build_fused(&QUAD_TABLES[1], 0, true),
    ]
});

/// Décode un motif de `FUSED_BITS` bits (MSB en tête) avec la table pas à pas.
fn decode_pattern(table: &HuffmanTable, pattern: u32) -> Option<(u8, u32)> {
    let mut base = 0usize;
    let mut bits = table.root_bits;
    let mut used = 0u32;
    loop {
        if used + bits > 32 {
            return None;
        }
        let index = ((u64::from(pattern) << (32 + used)) >> (64 - bits)) as usize;
        let entry = table.lookup[base + index];
        if entry & 0x8000 == 0 {
            let length = u32::from(entry >> 8);
            return (length != 0).then_some((entry as u8, used + length));
        }
        used += bits;
        base = usize::from(entry & 0x07FF);
        bits = u32::from((entry >> 11) & 0x0F);
    }
}

fn build_fused(table: &HuffmanTable, linbits: u32, quads: bool) -> Box<FusedTable> {
    let mut entries = Box::new([0u16; 1 << FUSED_BITS]);
    for (pattern, entry) in entries.iter_mut().enumerate() {
        *entry = fused_entry(table, linbits, quads, pattern as u32);
    }
    entries
}

/// Entrée combinée d'un motif de `FUSED_BITS` bits.
fn fused_entry(table: &HuffmanTable, linbits: u32, quads: bool, pattern: u32) -> u16 {
    let aligned = pattern << (32 - FUSED_BITS);
    let Some((value, length)) = decode_pattern(table, aligned) else {
        return FUSED_SLOW;
    };
    if length > FUSED_BITS {
        return FUSED_SLOW;
    }
    let bit = |position: u32| (aligned >> (31 - position)) & 1;
    let mut position = length;
    if quads {
        let mut signs = 0u16;
        for k in (0..4).rev() {
            if value & (1 << k) != 0 {
                if position >= FUSED_BITS {
                    return FUSED_SLOW;
                }
                signs |= (bit(position) as u16) << k;
                position += 1;
            }
        }
        u16::from(value & 0x0F) | (signs << 4) | ((position as u16) << 10)
    } else {
        let (x, y) = (value >> 4, value & 0x0F);
        if linbits > 0 && (x == 15 || y == 15) {
            return u16::from(x) | (u16::from(y) << 4) | ((length as u16) << 10) | FUSED_ESCAPE;
        }
        let mut signs = 0u16;
        for (shift, magnitude) in [(8, x), (9, y)] {
            if magnitude != 0 {
                if position >= FUSED_BITS {
                    return FUSED_SLOW;
                }
                signs |= (bit(position) as u16) << shift;
                position += 1;
            }
        }
        u16::from(x) | (u16::from(y) << 4) | signs | ((position as u16) << 10)
    }
}

pub(super) struct HuffmanReader<'a> {
    data: &'a [u8],
    /// Prochain octet à charger (peut dépasser la fin : zéros).
    next: usize,
    /// Bits non lus, alignés sur le bit de poids fort ; les autres sont nuls.
    cache: u64,
    available: u32,
    /// Bits consommés depuis le début de `data`.
    consumed: usize,
}

impl<'a> HuffmanReader<'a> {
    /// Lecteur placé au bit `position` de `data`.
    pub(super) fn new(data: &'a [u8], position: usize) -> Self {
        let mut reader = Self {
            data,
            next: position / 8,
            cache: 0,
            available: 0,
            consumed: position & !7,
        };
        reader.refill();
        reader.skip((position & 7) as u32);
        reader
    }

    /// Garantit au moins 56 bits dans le cache : de quoi lire un code (19 bits au plus) et ses
    /// deux échappements et signes (28 bits au plus).
    #[inline(always)]
    pub(super) fn refill(&mut self) {
        if self.available < 56 {
            let word = match self.data.get(self.next..self.next + 8) {
                Some(bytes) => u64::from_be_bytes(bytes.try_into().unwrap()),
                None => {
                    let mut bytes = [0u8; 8];
                    for (index, byte) in bytes.iter_mut().enumerate() {
                        *byte = self.data.get(self.next + index).copied().unwrap_or(0);
                    }
                    u64::from_be_bytes(bytes)
                }
            };
            // Seuls les octets entiers qui tiennent dans le cache sont gardés.
            let count = (64 - self.available) / 8;
            let kept = self.available + 8 * count;
            let mask = u64::MAX.checked_shr(kept).map_or(u64::MAX, |low| !low);
            self.cache |= (word >> self.available) & mask;
            self.available += 8 * count;
            self.next += count as usize;
        }
    }

    /// Consulte `count` bits (1 à 32) ; le cache doit en contenir assez.
    #[inline(always)]
    pub(super) fn peek(&self, count: u32) -> u32 {
        (self.cache >> (64 - count)) as u32
    }

    #[inline(always)]
    pub(super) fn skip(&mut self, count: u32) {
        self.cache <<= count;
        self.available -= count;
        self.consumed += count as usize;
    }

    /// Lit `count` bits (0 à 32) ; le cache doit en contenir assez.
    #[inline(always)]
    pub(super) fn bits(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        let value = self.peek(count);
        self.skip(count);
        value
    }

    /// Bit de signe d'une valeur : lu (et consommé) seulement si `present`, sans branchement.
    #[inline(always)]
    pub(super) fn sign(&mut self, present: bool) -> u32 {
        let present = u32::from(present);
        let sign = self.peek(1) & present;
        self.skip(present);
        sign
    }

    #[inline(always)]
    pub(super) fn position(&self) -> usize {
        self.consumed
    }

    /// Bits réellement présents dans les données.
    pub(super) fn len(&self) -> usize {
        self.data.len() * 8
    }

    /// Lit un code (au plus 19 bits, cache rechargé au préalable) : (x << 4) | y pour les
    /// grandes valeurs, vwxy pour les quadruplets.
    #[inline(always)]
    pub(super) fn code(&mut self, table: &HuffmanTable) -> io::Result<u8> {
        let mut base = 0usize;
        let mut bits = table.root_bits;
        loop {
            let entry = table.lookup[base + self.peek(bits) as usize];
            if entry & 0x8000 == 0 {
                let length = u32::from(entry >> 8);
                if length == 0 {
                    return Err(invalid_data("Code de Huffman MPEG invalide"));
                }
                self.skip(length);
                return Ok(entry as u8);
            }
            self.skip(bits);
            base = usize::from(entry & 0x07FF);
            bits = u32::from((entry >> 11) & 0x0F);
        }
    }
}

#[cfg(test)]
#[path = "mpeg_audio_huffman_tests.rs"]
mod tests;
