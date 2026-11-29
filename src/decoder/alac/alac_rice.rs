//! Codage de Rice adaptatif d'ALAC (dyn_decomp d'Apple) : résidus et plages de zéros.

use crate::decoder::bit_reader::BitReader;
use std::io;

/// Au-delà de ce préfixe unaire, la valeur suit en clair.
const ESCAPE_PREFIX: u32 = 9;
/// Moyenne plafonnée après une valeur hors norme.
const MEAN_CLAMP: u32 = 0xFFFF;
/// Sous ce seuil de moyenne, une plage de zéros est codée.
const ZERO_RUN_THRESHOLD: u32 = 128;

/// Paramètres adaptatifs d'un canal.
#[derive(Debug, Clone, Copy)]
pub(super) struct RiceParams {
    /// Moyenne initiale (mb du cookie).
    pub mean: u32,
    /// Paramètre k maximal (kb du cookie).
    pub k_limit: u32,
    /// Facteur d'adaptation : (pb du cookie × facteur du canal) / 4.
    pub factor: u32,
}

#[inline(always)]
fn log2_mean(mean: u32) -> u32 {
    31 - ((mean >> 9) + 3).leading_zeros()
}

/// Lit une valeur de Rice : préfixe unaire de 1, puis `k` bits ; au-delà de 9 bits de
/// préfixe, la valeur suit sur `escape_bits` bits.
#[inline(always)]
fn read_rice(reader: &mut BitReader<'_>, k: u32, escape_bits: u32) -> io::Result<u32> {
    let bits = reader.peek_bits(32);
    let prefix = (!bits).leading_zeros();
    if prefix >= ESCAPE_PREFIX {
        reader.consume(ESCAPE_PREFIX)?;
        return reader.read_bits(escape_bits);
    }
    match k {
        0 => {
            reader.consume(prefix + 1)?;
            Ok(0)
        }
        1 => {
            reader.consume(prefix + 1)?;
            Ok(prefix)
        }
        _ => {
            // k ≤ 23 et préfixe ≤ 8 : le suffixe est déjà dans les 32 bits consultés.
            let suffix = (bits << (prefix + 1)) >> (32 - k);
            // Suffixe 0 ou 1 : un bit de moins est consommé (sans branchement).
            let long = u32::from(suffix >= 2);
            reader.consume(prefix + k + long)?;
            Ok((prefix << k) - prefix + suffix.wrapping_sub(1) * long)
        }
    }
}

/// Décode `out.len()` résidus signés ; `escape_bits` est la largeur des valeurs en clair.
pub(super) fn decode_residuals(
    reader: &mut BitReader<'_>,
    out: &mut [i32],
    params: RiceParams,
    escape_bits: u32,
) -> io::Result<()> {
    let len = out.len();
    let mut mean = params.mean;
    let mut toggle = 0u32;
    let mut index = 0;
    while index < len {
        let k = log2_mean(mean).min(params.k_limit);
        let value = read_rice(reader, k, escape_bits)?.wrapping_add(toggle);
        // Le bit de poids faible porte le signe.
        out[index] = (value >> 1) as i32 ^ -((value & 1) as i32);
        index += 1;
        toggle = 0;
        if value > MEAN_CLAMP {
            mean = MEAN_CLAMP;
        } else {
            mean = mean
                .wrapping_add(params.factor * value)
                .wrapping_sub(params.factor.wrapping_mul(mean) >> 9);
        }
        if mean < ZERO_RUN_THRESHOLD && index < len {
            let k = (mean.leading_zeros() - 24 + ((mean + 16) >> 6)).min(params.k_limit);
            let zeros = read_rice(reader, k, 16)? as usize;
            if zeros < MEAN_CLAMP as usize {
                toggle = 1;
            }
            let end = len.min(index + zeros);
            out[index..end].fill(0);
            index = end;
            mean = 0;
        }
    }
    Ok(())
}
