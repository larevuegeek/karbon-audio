//! Transformée hybride adaptative E-AC-3 (annexe E § E.2.4) : pointeurs `hebap`,
//! quantification vectorielle (VQ) et à gain adaptatif (GAQ) des six mantisses d'un
//! coefficient sur la trame, puis DCT-II inverse de six points.

use super::ac3_dither::Ac3Random;
use super::eac3_vq_tables::VQ_TABLES;
use super::ac3_bit_reader::Ac3BitReader;
use std::io;

/// Tableau E.2.1 : pointeurs d'allocation à haute efficacité.
pub(super) const HEBAP_TAB: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 8, 8, 9, 9, 9, 10,
    10, 10, 10, 11, 11, 11, 11, 12, 12, 12, 12, 13, 13, 13, 13, 14,
    14, 14, 14, 15, 15, 15, 15, 16, 16, 16, 16, 17, 17, 17, 17, 18,
    18, 18, 18, 18, 18, 18, 18, 19, 19, 19, 19, 19, 19, 19, 19, 19,
];

/// Tableau E.2.2 : bits par `hebap` (index VQ de 1 à 7, mantisse GAQ au-delà).
const BITS: [u32; 20] = [0, 2, 3, 4, 5, 7, 8, 9, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

/// Tableau E.2.6 : constantes de remappage, fractions sur 16 bits (hebap 8 à 19 / 8 à 16).
const REMAP_GAIN_1: [i16; 12] = [
    0x1249, 0x0889, 0x0421, 0x0208, 0x0102, 0x0081, 0x0040, 0x0020, 0x0010, 0x0008, 0x0002, 0,
];
const REMAP_A: [[u16; 9]; 2] = [
    [0xd555, 0xc925, 0xc444, 0xc211, 0xc104, 0xc081, 0xc040, 0xc020, 0xc010],
    [0xedb7, 0xe666, 0xe319, 0xe186, 0xe0c2, 0xe060, 0xe030, 0xe018, 0xe00c],
];
const REMAP_B_NEGATIVE: [[u16; 9]; 2] = [
    [0xeaab, 0xd249, 0xc889, 0xc421, 0xc208, 0xc102, 0xc081, 0xc040, 0xc020],
    [0xfb6e, 0xeccd, 0xe632, 0xe30c, 0xe183, 0xe0c1, 0xe060, 0xe030, 0xe018],
];

#[inline]
fn fraction(value: u16) -> f32 {
    f32::from(value as i16) / 32768.0
}

/// Lit les mantisses AHT d'un canal (bloc 0) et applique la DCT inverse : `pre[bin][blk]`
/// reçoit la mantisse du bloc `blk`, avant application de l'exposant.
pub(super) fn read_aht_mantissas(
    reader: &mut Ac3BitReader<'_>,
    hebap: &[u8; 256],
    start: usize,
    end: usize,
    random: &mut Ac3Random,
    pre: &mut [[f32; 6]; 256],
    ffmpeg_compat: bool,
) -> io::Result<()> {
    let mode = reader.bits(2);
    let end_bap = if mode < 2 { 12 } else { 17 };
    // Gains GAQ : un par coefficient actif (modes 1 et 2), ou groupés par trois (mode 3).
    let mut gains = [0u8; 256];
    let mut count = 0;
    if mode != 0 {
        let active = hebap[start..end]
            .iter()
            .filter(|&&value| value > 7 && value < end_bap)
            .count();
        if mode < 3 {
            for gain in &mut gains[..active] {
                *gain = (reader.bits(1) as u8) << (mode - 1);
            }
        } else {
            let mut index = 0;
            while index < active {
                let code = reader.bits(5).min(26);
                let group = [code / 9, code % 9 / 3, code % 3];
                for value in group {
                    if index < 256 {
                        gains[index] = value as u8;
                    }
                    index += 1;
                }
            }
        }
    }
    for bin in start..end {
        let bap = usize::from(hebap[bin]);
        let values = &mut pre[bin];
        if bap == 0 {
            for value in values.iter_mut() {
                *value = random.aht_dither();
            }
        } else if bap < 8 {
            let table = VQ_TABLES[bap - 1];
            let index = reader.bits(BITS[bap]) as usize;
            // Compatibilité FFmpeg : sa table hebap 4 omet la première ligne de la norme
            // (index décalé d'un rang, dernier vecteur nul).
            let index = if ffmpeg_compat && bap == 4 { index + 1 } else { index };
            let vector = table.get(index).unwrap_or(&[0; 6]);
            for (value, &coded) in values.iter_mut().zip(vector) {
                *value = f32::from(coded) / 32768.0;
            }
        } else {
            let bits = BITS[bap.min(19)];
            let log_gain = if mode != 0 && bap < usize::from(end_bap) {
                let gain = gains.get(count).copied().unwrap_or(0);
                count += 1;
                u32::from(gain)
            } else {
                0
            };
            let small_bits = bits - log_gain;
            for value in values.iter_mut() {
                let small = reader.signed(small_bits);
                *value = if log_gain != 0 && small == -(1 << (small_bits - 1)) {
                    // Étiquette : grande mantisse codée à la suite, puis remappée.
                    let large_bits = bits - (2 - log_gain);
                    let x = reader.signed(large_bits) as f32 / (1u32 << (large_bits - 1)) as f32;
                    let table = (log_gain - 1) as usize;
                    let a = fraction(REMAP_A[table][bap - 8]);
                    let b = if x >= 0.0 {
                        0.5 / (1 << (log_gain - 1)) as f32
                    } else {
                        fraction(REMAP_B_NEGATIVE[table][bap - 8])
                    };
                    x + a * x + b
                } else {
                    let x = small as f32 / (1u32 << (bits - 1)) as f32;
                    if log_gain == 0 {
                        x + f32::from(REMAP_GAIN_1[bap - 8]) / 32768.0 * x
                    } else {
                        x
                    }
                };
            }
        }
        idct6(values);
    }
    Ok(())
}

/// DCT inverse (§ E.2.4.5) : C(m) = √2 · Σ R_j X(j) cos(π j (2m + 1) / 12), R_0 = 1/√2.
/// Matrice précalculée (double précision, arrondie à 9 décimales).
// Table homogène recopiée de la norme : 1/√2 et √2 y restent écrits en décimal.
#[allow(clippy::approx_constant)]
const IDCT_MATRIX: [[f32; 6]; 6] = [
    [1.000000000, 1.366025404, 1.224744871, 1.000000000, 0.707106781, 0.366025404],
    [1.000000000, 1.000000000, 0.000000000, -1.000000000, -1.414213562, -1.000000000],
    [1.000000000, 0.366025404, -1.224744871, -1.000000000, 0.707106781, 1.366025404],
    [1.000000000, -0.366025404, -1.224744871, 1.000000000, 0.707106781, -1.366025404],
    [1.000000000, -1.000000000, -0.000000000, 1.000000000, -1.414213562, 1.000000000],
    [1.000000000, -1.366025404, 1.224744871, -1.000000000, 0.707106781, -0.366025404],
];

fn idct6(values: &mut [f32; 6]) {
    let input = *values;
    for (value, row) in values.iter_mut().zip(&IDCT_MATRIX) {
        *value = input.iter().zip(row).map(|(x, c)| x * c).sum();
    }
}

#[cfg(test)]
#[path = "eac3_aht_tests.rs"]
mod tests;
