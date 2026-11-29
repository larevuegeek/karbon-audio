//! Canal LFE du LBR (clause 9.6.5) : 64 échantillons décimés par trame, codés en ADPCM sur
//! 16 ou 24 bits (selon la taille du chunk), puis interpolés par cinq cellules biquadratiques.

use super::dts_lbr::LbrDecoder;
use super::dts_lbr_bits::LbrBits;
use super::dts_lbr_tables::{
    LFE_DELTA_INDEX_16, LFE_DELTA_INDEX_24, LFE_IIR, LFE_STEP_SIZE_16, LFE_STEP_SIZE_24,
};
use crate::decoder::invalid_data;
use std::io;

/// Variante ADPCM : bits de la valeur initiale, bits d'un code, tables de pas.
struct Adpcm {
    start_bits: u32,
    code_bits: u32,
    steps: &'static [f32],
    deltas: &'static [i8],
}

impl LbrDecoder {
    /// Chunk LFE : 52 octets au moins en 24 bits, 35 en 16 bits.
    pub(super) fn parse_lfe(&mut self, bits: &mut LbrBits, len: usize) -> io::Result<()> {
        let adpcm = if len >= 52 {
            Adpcm {
                start_bits: 24,
                code_bits: 6,
                steps: &LFE_STEP_SIZE_24,
                deltas: &LFE_DELTA_INDEX_24,
            }
        } else if len >= 35 {
            Adpcm {
                start_bits: 16,
                code_bits: 4,
                steps: &LFE_STEP_SIZE_16,
                deltas: &LFE_DELTA_INDEX_16,
            }
        } else {
            return Err(invalid_data("Chunk LFE trop court"));
        };
        let magnitude_bits = adpcm.start_bits - 1;
        let start = bits.bits(adpcm.start_bits);
        let magnitude = (start & ((1 << magnitude_bits) - 1)) as i32;
        let value_max = (1 << magnitude_bits) - 1;
        // Valeur initiale en signe et magnitude.
        let signed = if start >> magnitude_bits != 0 { -magnitude } else { magnitude };
        let mut value = signed as f32 * (1.0 / value_max as f32);
        let step_max = adpcm.steps.len() as i32 - 1;
        let mut step_index = bits.bits(8) as i32;
        if step_index > step_max {
            return Err(invalid_data("Pas LFE invalide"));
        }
        let mut step = adpcm.steps[step_index as usize];
        let sign = 1u32 << (adpcm.code_bits - 1);
        for i in 0..64 {
            let code = bits.bits(adpcm.code_bits);
            // Écart : pas × (1/signe + bits de magnitude pondérés de 1 à 1/2^(bits-2)).
            let mut delta = step * (1.0 / sign as f32);
            for bit in (0..adpcm.code_bits - 1).rev() {
                if code & (1 << bit) != 0 {
                    delta += step * (1.0 / (1u32 << (adpcm.code_bits - 2 - bit)) as f32);
                }
            }
            if code & sign != 0 {
                value = (value - delta).max(-3.0);
            } else {
                value = (value + delta).min(3.0);
            }
            step_index = (step_index + i32::from(adpcm.deltas[(code & (sign - 1)) as usize]))
                .clamp(0, step_max);
            step = adpcm.steps[step_index as usize];
            self.lfe_data[i] = value * self.lfe_scale;
        }
        Ok(())
    }

    /// Interpolation du LFE : chaque échantillon décimé suivi de zéros traverse les cinq
    /// cellules du filtre.
    pub(super) fn interpolate_lfe(&mut self, output: &mut [f32]) {
        let factor = 16 << self.freq_range;
        let history = &mut self.lfe_history;
        let mut position = 0;
        for &input in &self.lfe_data {
            let mut result = input;
            for _ in 0..factor {
                for (cell, iir) in history.iter_mut().zip(&LFE_IIR) {
                    let tmp = cell[0] * iir[0] + cell[1] * iir[1] + result;
                    result = cell[0] * iir[2] + cell[1] * iir[3] + tmp;
                    cell[0] = cell[1];
                    cell[1] = tmp;
                }
                output[position] = result;
                position += 1;
                result = 0.0;
            }
        }
    }
}
