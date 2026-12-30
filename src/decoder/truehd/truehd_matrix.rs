//! Matrices primitives : chacune remplace un canal par une combinaison de tous, plus du
//! bruit pseudo-aléatoire reproductible et, au besoin, un bit de poids faible transmis.

use super::truehd_filter::MAX_FRAMES;
use super::truehd_layout::MAX_CHANNELS;

/// Canaux du flux, puis les deux canaux de bruit des flux `Noise::Channels`.
pub(crate) const PLANES: usize = MAX_CHANNELS + 2;
pub(crate) type Samples = [[i32; MAX_FRAMES]; PLANES];

const COEFFICIENT_BITS: u32 = 14;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Matrix {
    pub output: usize,
    pub has_low_bits: bool,
    pub noise_shift: u32,
    /// Virgule fixe, 14 bits après la virgule.
    pub coefficients: [i32; PLANES],
}

/// Emploi du générateur de bruit, selon le mot de synchronisation du sous-flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Noise {
    /// 0x31EA : deux canaux supplémentaires, combinés par les coefficients.
    #[default]
    Channels,
    /// 0x31EB : une suite unique, ajoutée au résultat selon `noise_shift`.
    Table,
}

/// Registre à décalage de 23 bits, x²³ + x⁵ + 1.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Generator {
    pub seed: u32,
}

impl Generator {
    /// Avance de `count` bits (au plus 18).
    #[inline(always)]
    fn advance(&mut self, count: u32) {
        let out = self.seed >> (23 - count);
        self.seed = (self.seed << count ^ out ^ out << 5) & 0x7F_FFFF;
    }

    fn fill_channels(&mut self, samples: &mut Samples, first: usize, frames: usize, shift: u32) {
        for frame in 0..frames {
            samples[first][frame] = i32::from((self.seed >> 15) as i8) << shift;
            samples[first + 1][frame] = i32::from((self.seed >> 7) as i8) << shift;
            self.advance(16);
        }
    }

    fn fill_table(&mut self, noise: &mut [i8]) {
        for value in noise {
            *value = super::truehd_noise::TABLE[(self.seed >> 15) as usize];
            self.advance(8);
        }
    }
}

/// Ce qu'il faut pour passer des canaux décodés aux canaux de sortie.
pub(crate) struct Rematrix<'a> {
    pub matrices: &'a [Matrix],
    /// Bits de poids faible transmis : un par matrice, par échantillon.
    pub low_bits: &'a [u16; MAX_FRAMES],
    pub quant_shifts: &'a [u32; MAX_CHANNELS],
    pub channels: usize,
    pub noise: Noise,
    pub noise_channel_shift: u32,
}

impl Rematrix<'_> {
    pub fn run(&self, samples: &mut Samples, frames: usize, generator: &mut Generator) {
        let mut table = [0i8; 256];
        // Puissance de deux au-dessus de la durée d'une unité : 64, 128 ou 256.
        let table = &mut table[..frames.max(40).next_power_of_two()];
        let mut sources = self.channels;
        match self.noise {
            Noise::Channels => {
                generator.fill_channels(samples, sources, frames, self.noise_channel_shift);
                sources += 2;
            }
            Noise::Table => generator.fill_table(table),
        }

        for (index, matrix) in self.matrices.iter().enumerate() {
            let mut sums = [0i64; MAX_FRAMES];
            let sums = &mut sums[..frames];
            for (plane, &coefficient) in samples[..sources].iter().zip(&matrix.coefficients) {
                if coefficient != 0 {
                    for (sum, &sample) in sums.iter_mut().zip(plane) {
                        *sum += i64::from(sample) * i64::from(coefficient);
                    }
                }
            }
            if self.noise == Noise::Table && matrix.noise_shift != 0 {
                // Chaque matrice lit la suite avec son propre départ et son propre pas.
                let start = self.matrices.len() - index;
                for (frame, sum) in sums.iter_mut().enumerate() {
                    let noise = table[(start + frame * (2 * start + 1)) & (table.len() - 1)];
                    *sum += i64::from(noise) << (matrix.noise_shift + 7);
                }
            }
            let mask = -1 << self.quant_shifts[matrix.output];
            for (sample, &sum) in samples[matrix.output].iter_mut().zip(&*sums) {
                *sample = (sum >> COEFFICIENT_BITS) as i32 & mask;
            }
            if matrix.has_low_bits {
                for (sample, &bits) in samples[matrix.output][..frames]
                    .iter_mut()
                    .zip(self.low_bits)
                {
                    *sample = sample.wrapping_add(i32::from(bits >> index & 1));
                }
            }
        }
    }
}
