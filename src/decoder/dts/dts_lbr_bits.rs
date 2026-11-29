//! Lecture des chunks LBR (ETSI TS 102 114, clause 9) : bits rangés poids faible d'abord, et
//! codes de Huffman des tables LBR. Comme le décodeur de référence, une lecture au-delà de la
//! fin du chunk renvoie les octets qui suivent (puis des zéros) et la position ne dépasse pas
//! la fin de plus de 8 bits : `left` devient alors négatif, et les vérifications de longueur
//! du décodeur LBR s'appuient sur ce comportement.

use super::dts_lbr_tables::{
    AVG_G3, DAMP, DPH, FST_RSD_AMP, GRID_2, GRID_3, RSD, RSD_AMP, RSD_APPRX, ST_GRID, TNL_GRP_0,
    TNL_GRP_1, TNL_GRP_2, TNL_GRP_3, TNL_GRP_4, TNL_SCF,
};
use std::sync::LazyLock;

/// Lecteur de bits d'un chunk : `data` commence au chunk et peut se poursuivre au-delà.
pub(super) struct LbrBits<'a> {
    data: &'a [u8],
    size: usize,
    index: usize,
}

impl<'a> LbrBits<'a> {
    /// Chunk de `length` octets en tête de `data`.
    pub(super) fn new(data: &'a [u8], length: usize) -> Self {
        Self {
            data,
            size: length * 8,
            index: 0,
        }
    }

    /// Bits restants (négatif après une lecture au-delà de la fin).
    pub(super) fn left(&self) -> isize {
        self.size as isize - self.index as isize
    }

    /// `count` bits (32 au plus) à la position courante, sans avancer.
    fn peek(&self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        let byte = self.index / 8;
        let word = match self.data.get(byte..byte + 8) {
            Some(bytes) => u64::from_le_bytes(bytes.try_into().unwrap_or_default()),
            None => (0..8).fold(0u64, |word, k| {
                word | u64::from(self.data.get(byte + k).copied().unwrap_or(0)) << (8 * k)
            }),
        };
        ((word >> (self.index % 8)) & ((1u64 << count) - 1)) as u32
    }

    fn skip(&mut self, count: usize) {
        self.index = (self.index + count).min(self.size + 8);
    }

    /// `count` bits (0 à 32).
    pub(super) fn bits(&mut self, count: u32) -> u32 {
        let value = self.peek(count);
        self.skip(count as usize);
        value
    }

    pub(super) fn bit(&mut self) -> bool {
        self.bits(1) != 0
    }

    /// Avance jusqu'à la fin du chunk.
    pub(super) fn skip_to_end(&mut self) {
        if let Ok(left) = usize::try_from(self.left()) {
            self.skip(left);
        }
    }

    /// Point de contrôle : faux s'il reste `count` bits ; sinon la lecture du chunk s'arrête
    /// (position portée à la fin si elle ne l'a pas dépassée).
    pub(super) fn exhausted(&mut self, count: usize) -> bool {
        let left = self.left();
        if left < 0 {
            return true;
        }
        if (left as usize) < count {
            self.skip_to_end();
            return true;
        }
        false
    }

    /// Code de Huffman ; un code d'échappement (symbole -1) est suivi de la valeur rare sur
    /// 1 à 8 bits.
    pub(super) fn vlc(&mut self, book: &LbrCodebook) -> u32 {
        match self.symbol(book) {
            Some(value) => value,
            None => {
                let count = self.bits(3) + 1;
                self.bits(count)
            }
        }
    }

    /// Symbole d'un code (`None` pour l'échappement).
    pub(super) fn symbol(&mut self, book: &LbrCodebook) -> Option<u32> {
        let entry = book.entries[self.peek(book.bits) as usize];
        self.skip(usize::from(entry.length));
        (entry.symbol >= 0).then_some(entry.symbol as u32)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Entry {
    symbol: i16,
    length: u8,
}

/// Table de décodage directe : indexée par les `bits` prochains bits (le premier lu en poids
/// faible), elle donne le symbole et la longueur du code qui les commence.
pub(super) struct LbrCodebook {
    bits: u32,
    entries: Vec<Entry>,
}

impl LbrCodebook {
    /// Codes attribués dans l'ordre de la table, croissants (attribution canonique), le
    /// premier bit lu étant le poids fort du code ; `offset` est ajouté aux symboles.
    pub(super) fn new(codes: &[(u8, u8)], offset: i16) -> Self {
        let bits = u32::from(codes.iter().map(|&(_, length)| length).max().unwrap_or(1));
        let mut entries = vec![Entry::default(); 1 << bits];
        let mut code = 0u64;
        for &(symbol, length) in codes {
            let length = u32::from(length);
            let value = (code >> (32 - length)) as u32;
            code += 1u64 << (32 - length);
            // Code lu poids fort d'abord : ses bits inversés forment le début de l'index.
            let reversed = value.reverse_bits() >> (32 - length);
            for high in 0..1u32 << (bits - length) {
                entries[(reversed | (high << length)) as usize] = Entry {
                    symbol: i16::from(symbol) + offset,
                    length: length as u8,
                };
            }
        }
        Self { bits, entries }
    }
}

/// Tables de Huffman LBR, construites au premier usage.
pub(super) struct LbrCodebooks {
    pub tnl_grp: [LbrCodebook; 5],
    pub tnl_scf: LbrCodebook,
    pub damp: LbrCodebook,
    pub dph: LbrCodebook,
    pub fst_rsd_amp: LbrCodebook,
    pub rsd_apprx: LbrCodebook,
    pub rsd_amp: LbrCodebook,
    pub avg_g3: LbrCodebook,
    pub st_grid: LbrCodebook,
    pub grid_2: LbrCodebook,
    pub grid_3: LbrCodebook,
    pub rsd: LbrCodebook,
}

pub(super) static CODEBOOKS: LazyLock<LbrCodebooks> = LazyLock::new(|| LbrCodebooks {
    tnl_grp: [
        LbrCodebook::new(&TNL_GRP_0, -1),
        LbrCodebook::new(&TNL_GRP_1, -1),
        LbrCodebook::new(&TNL_GRP_2, -1),
        LbrCodebook::new(&TNL_GRP_3, -1),
        LbrCodebook::new(&TNL_GRP_4, -1),
    ],
    tnl_scf: LbrCodebook::new(&TNL_SCF, -1),
    damp: LbrCodebook::new(&DAMP, -1),
    dph: LbrCodebook::new(&DPH, -1),
    fst_rsd_amp: LbrCodebook::new(&FST_RSD_AMP, -1),
    rsd_apprx: LbrCodebook::new(&RSD_APPRX, -1),
    rsd_amp: LbrCodebook::new(&RSD_AMP, -1),
    avg_g3: LbrCodebook::new(&AVG_G3, -1),
    st_grid: LbrCodebook::new(&ST_GRID, -1),
    grid_2: LbrCodebook::new(&GRID_2, -1),
    grid_3: LbrCodebook::new(&GRID_3, -1),
    rsd: LbrCodebook::new(&RSD, 0),
});

#[cfg(test)]
#[path = "dts_lbr_bits_tests.rs"]
mod tests;
