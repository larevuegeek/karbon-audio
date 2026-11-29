//! Décodeur arithmétique binaire de DST (ISO/IEC 14496-3, sous-partie 10, « Arithmetic
//! Coded Data ») : registres A (intervalle) et C (code) de 12 bits, probabilités de 1 à 128
//! en 256e. Le premier bit des données arithmétiques n'est pas lu (toujours 0) ; au-delà de
//! la fin de la trame, les bits valent 0, comme dans le décodeur de référence.

/// Intervalle initial ; A est ensuite maintenu dans [2^11, 2^12).
const RANGE_INIT: u32 = (1 << 12) - 1;

pub(crate) struct DstArithmeticDecoder<'a> {
    data: &'a [u8],
    /// Prochain octet à charger dans le cache.
    next: usize,
    /// Bits non lus alignés sur le poids fort ; au-delà de `available`, des zéros.
    cache: u64,
    available: u32,
    range: u32,
    code: u32,
}

impl<'a> DstArithmeticDecoder<'a> {
    /// `bit_offset` : position du premier bit des données arithmétiques dans `data`.
    pub(crate) fn new(data: &'a [u8], bit_offset: usize) -> Self {
        let mut decoder = Self {
            data,
            next: (bit_offset / 8).min(data.len()),
            cache: 0,
            available: 0,
            range: RANGE_INIT,
            code: 0,
        };
        // Bits de l'octet entamé, puis le premier bit des données (non significatif).
        decoder.read((bit_offset % 8) as u32 + 1);
        decoder.code = decoder.read(12);
        decoder
    }

    #[inline(always)]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.get(self.next..self.next + 8) {
            let word = u64::from_be_bytes(bytes.try_into().unwrap_or([0; 8]));
            let count = (64 - self.available) / 8;
            self.cache |= word >> self.available;
            self.available += count * 8;
            self.next += count as usize;
            if self.available < 64 {
                self.cache &= !(u64::MAX >> self.available);
            }
        } else {
            while self.available <= 56 && self.next < self.data.len() {
                self.cache |= u64::from(self.data[self.next]) << (56 - self.available);
                self.available += 8;
                self.next += 1;
            }
        }
    }

    /// Lit `count` bits (0 à 32) ; des zéros après la fin des données.
    #[inline(always)]
    fn read(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        if self.available < count {
            self.refill();
        }
        let value = (self.cache >> (64 - count)) as u32;
        self.cache <<= count;
        self.available = self.available.saturating_sub(count);
        value
    }

    /// Décode un bit. `probability` (1 à 128) : part, en 256e, du sous-intervalle haut
    /// (bit 0). Renvoie `true` pour le sous-intervalle bas, le plus probable.
    /// Sans branche hors rechargement du cache : le symbole est imprévisible.
    #[inline(always)]
    pub(crate) fn decode(&mut self, probability: u32) -> bool {
        debug_assert!((1..=128).contains(&probability));
        let range = self.range;
        // A × p / 256 approché par les 4 bits de poids fort de A, arrondis.
        let upper = ((range >> 8) | ((range >> 7) & 1)) * probability;
        let lower = range - upper;
        let bit = self.code < lower;
        let (range, code) = if bit { (lower, self.code) } else { (upper, self.code.wrapping_sub(lower)) };
        // Renormalisation : A ramené dans [2^11, 2^12) ; il reste supérieur à 8, d'où au plus
        // 8 bits lus (0 le plus souvent).
        let shift = range.leading_zeros().saturating_sub(20);
        self.range = range << shift;
        self.code = (code << shift) | self.read_short(shift);
        bit
    }

    /// Lit `count` bits (0 à 8) ; des zéros après la fin des données.
    #[inline(always)]
    fn read_short(&mut self, count: u32) -> u32 {
        if self.available < count {
            self.refill();
        }
        // Double décalage : `count` peut valoir 0.
        let value = ((self.cache >> 1) >> (63 - count)) as u32;
        self.cache <<= count;
        self.available = self.available.saturating_sub(count);
        value
    }
}

#[cfg(test)]
#[path = "dst_arithmetic_decoder_tests.rs"]
mod tests;
