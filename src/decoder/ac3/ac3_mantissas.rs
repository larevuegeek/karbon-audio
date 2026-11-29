//! Mantisses quantifiées (A/52 § 6.3) : codes symétriques groupés (bap 1, 2 et 4) ou isolés
//! (bap 3 et 5), complément à deux (bap 6 à 15) et dither des mantisses à 0 bit.

use super::ac3_dither::Ac3Random;
use super::ac3_tables::{GROUP_3, GROUP_5, GROUP_11, LEVELS_7, LEVELS_15, POW2_NEG, QUANT_BITS};
use super::ac3_bit_reader::Ac3BitReader;
use std::io;

/// Groupes entamés : partagés par tous les canaux d'un bloc (§ 6.3.5).
#[derive(Default, Clone, Copy)]
pub(super) struct MantissaGroups {
    three: [f32; 3],
    three_left: usize,
    five: [f32; 3],
    five_left: usize,
    eleven: [f32; 2],
    eleven_left: usize,
}

impl MantissaGroups {
    pub(super) fn reset(&mut self) {
        self.three_left = 0;
        self.five_left = 0;
        self.eleven_left = 0;
    }
}

/// 2^-e pour tout exposant d'un octet : indexation sans contrôle de bornes.
const EXPONENT_SCALE: [f32; 256] = {
    let mut table = [0.0f32; 256];
    let mut index = 0;
    while index < 64 {
        table[index] = POW2_NEG[index];
        index += 1;
    }
    table
};

/// Lit les mantisses `[start, end)` et rend les coefficients (mantisse × 2^-exposant).
#[allow(clippy::too_many_arguments)]
pub(super) fn read_mantissas(
    reader: &mut Ac3BitReader<'_>,
    bap: &[u8; 256],
    exponents: &[u8; 256],
    start: usize,
    end: usize,
    dither: bool,
    random: &mut Ac3Random,
    groups: &mut MantissaGroups,
    coefficients: &mut [f32; 256],
) -> io::Result<()> {
    let (end, start) = (end.min(256), start.min(end.min(256)));
    // État des groupes en variables locales pendant la boucle (registres).
    let MantissaGroups {
        mut three,
        mut three_left,
        mut five,
        mut five_left,
        mut eleven,
        mut eleven_left,
    } = *groups;
    let targets = coefficients[start..end].iter_mut().zip(&bap[start..end]).zip(&exponents[start..end]);
    for ((coefficient, &bap), &exponent) in targets {
        let value = match bap {
            0 => {
                if dither {
                    random.dither()
                } else {
                    0.0
                }
            }
            1 => {
                if three_left == 0 {
                    three = GROUP_3[reader.bits(5) as usize];
                    three_left = 3;
                }
                three_left -= 1;
                three[(2 - three_left) % 3]
            }
            2 => {
                if five_left == 0 {
                    five = GROUP_5[reader.bits(7) as usize];
                    five_left = 3;
                }
                five_left -= 1;
                five[(2 - five_left) % 3]
            }
            3 => LEVELS_7[reader.bits(3) as usize & 7],
            4 => {
                if eleven_left == 0 {
                    eleven = GROUP_11[reader.bits(7) as usize];
                    eleven_left = 2;
                }
                eleven_left -= 1;
                eleven[(1 - eleven_left) & 1]
            }
            5 => LEVELS_15[reader.bits(4) as usize & 15],
            bap => {
                let bits = u32::from(QUANT_BITS[usize::from(bap & 15)]);
                reader.signed(bits) as f32 * POW2_NEG[(bits as usize).wrapping_sub(1) & 63]
            }
        };
        *coefficient = value * EXPONENT_SCALE[usize::from(exponent)];
    }
    *groups = MantissaGroups {
        three,
        three_left,
        five,
        five_left,
        eleven,
        eleven_left,
    };
    Ok(())
}
