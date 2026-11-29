//! Bruit pseudo-aléatoire du décodeur : dither des mantisses à 0 bit (A/52 § 6.3.4),
//! mantisses AHT nulles et bruit de l'extension spectrale (annexe E § E.2.6.4.2).
//!
//! La norme laisse le générateur libre (« any reasonably random sequence may be used »).
//! Choix documenté : générateur additif à retards 24 et 55 (Knuth, TAOCP vol. 2 § 3.2.2),
//! état initial dérivé par MD5 de la graine 0, consommé dans l'ordre de lecture des
//! mantisses. C'est la suite produite par le décodeur de FFmpeg : le bruit, qui représente
//! une part notable du signal décodé, devient ainsi vérifiable échantillon par échantillon.

use crate::decoder::md5::Md5;

pub(super) struct Ac3Random {
    state: [u32; 64],
    index: usize,
}

impl Ac3Random {
    pub(super) fn new() -> Self {
        let mut random = Self {
            state: [0; 64],
            index: 0,
        };
        random.reseed(0);
        random
    }

    /// État initial : les mots 8 à 63 viennent de MD5 successifs de (graine, rang), chaque
    /// condensé servant de base au suivant ; les mots 0 à 7 restent nuls.
    pub(super) fn reseed(&mut self, seed: u32) {
        let mut block = [0u8; 16];
        self.state = [0; 64];
        for start in (8..64).step_by(4) {
            block[..4].copy_from_slice(&seed.to_le_bytes());
            block[4] = start as u8;
            let mut digest = Md5::new();
            digest.update(&block);
            block = digest.finish();
            for (word, bytes) in self.state[start..start + 4].iter_mut().zip(block.chunks_exact(4)) {
                *word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            }
        }
        self.index = 0;
    }

    #[inline(always)]
    pub(super) fn next(&mut self) -> u32 {
        let index = self.index;
        let value = self.state[index.wrapping_sub(24) & 63]
            .wrapping_add(self.state[index.wrapping_sub(55) & 63]);
        self.state[index & 63] = value;
        self.index = index.wrapping_add(1);
        value
    }

    /// Dither d'une mantisse à 0 bit : uniforme dans ±0,707 (≈ ±1/√2), arithmétique entière
    /// sur 24 bits (1,0 = 2^23) comme la référence.
    #[inline(always)]
    pub(super) fn dither(&mut self) -> f32 {
        let value = (((self.next() >> 8) * 181) >> 8) as i32 - 5_931_008;
        value as f32 * (1.0 / 8_388_608.0)
    }

    /// Mantisse AHT nulle : uniforme dans ±0,5.
    #[inline(always)]
    pub(super) fn aht_dither(&mut self) -> f32 {
        let value = (self.next() & 0x7F_FFFF) as i32 - 0x40_0000;
        value as f32 * (1.0 / 8_388_608.0)
    }

    /// Bruit de l'extension spectrale : uniforme dans [-1, 1[.
    #[inline(always)]
    pub(super) fn noise(&mut self) -> f32 {
        self.next() as i32 as f32 * (-1.0 / 2_147_483_648.0)
    }
}

#[cfg(test)]
#[path = "ac3_dither_tests.rs"]
mod tests;
