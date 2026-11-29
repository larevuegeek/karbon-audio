//! Codage de Rice des versions 3.80 à 3.89 : flux de bits MSB-first, un tableau entier par
//! canal (le canal X d'abord). Quotient unaire (des 0 terminés par un 1), puis `k` bits.
//! 3.80–3.85 : `k` déduit d'une moyenne sur 64 valeurs ; 3.86–3.89 : moyenne glissante.

use super::ape_range_decoder::ApeRice;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Plus grand paramètre lisible d'un seul tenant.
const MAX_K: u32 = 25;

#[inline(always)]
fn to_signed(value: u32) -> i32 {
    if value & 1 != 0 {
        ((value >> 1) as i32).wrapping_add(1)
    } else {
        ((value >> 1) as i32).wrapping_neg()
    }
}

#[inline(always)]
fn read_rice(reader: &mut BitReader<'_>, k: u32) -> io::Result<u32> {
    let quotient = reader.read_unary()?;
    Ok(if k == 0 { quotient } else { quotient.wrapping_shl(k) | reader.read_bits(k)? })
}

/// Nombre de bits significatifs.
fn bit_length(value: u32) -> u32 {
    32 - value.leading_zeros()
}

fn too_many_bits() -> io::Error {
    invalid_data("Paramètre de Rice APE hors limites")
}

/// Tableau complet, versions 3.80 à 3.85.
pub(super) fn decode_array_3800(reader: &mut BitReader<'_>, output: &mut [i32]) -> io::Result<()> {
    let len = output.len();
    let mut sum = 0u32;
    for value in output.iter_mut().take(5) {
        let raw = read_rice(reader, 10)?;
        *value = raw as i32;
        sum = sum.wrapping_add(raw);
    }
    if len > 5 {
        let mut k = bit_length(sum / 10);
        for (index, value) in output.iter_mut().enumerate().take(64).skip(5) {
            if k >= 24 {
                return Err(too_many_bits());
            }
            let raw = read_rice(reader, k)?;
            *value = raw as i32;
            sum = sum.wrapping_add(raw);
            k = bit_length(sum / ((index as u32 + 1) * 2));
        }
        if k >= 24 {
            return Err(too_many_bits());
        }
        if len > 64 {
            k = bit_length(sum >> 7);
            if k > 24 {
                return Err(too_many_bits());
            }
            let mut maximum = 1u32 << (k + 7);
            let mut minimum = if k == 0 { 0 } else { 1u32 << (k + 6) };
            for index in 64..len {
                let raw = read_rice(reader, k)?;
                output[index] = raw as i32;
                sum = sum.wrapping_add(raw).wrapping_sub(output[index - 64] as u32);
                while sum < minimum {
                    k -= 1;
                    minimum = if k == 0 { 0 } else { minimum >> 1 };
                    maximum >>= 1;
                }
                while sum >= maximum {
                    k += 1;
                    if k > 24 {
                        return Err(too_many_bits());
                    }
                    maximum <<= 1;
                    minimum = if minimum == 0 { 128 } else { minimum << 1 };
                }
            }
        }
    }
    for value in output.iter_mut() {
        *value = to_signed(*value as u32);
    }
    Ok(())
}

/// Une valeur, versions 3.86 à 3.89 ; au-delà de 3.88, chaque série de 16 zéros du quotient
/// augmente `k` de 4.
#[inline(always)]
pub(super) fn decode_value_3860(reader: &mut BitReader<'_>, rice: &mut ApeRice, capped: bool) -> io::Result<i32> {
    let mut quotient = reader.read_unary()?;
    if capped {
        while quotient >= 16 {
            quotient -= 16;
            rice.k = rice.k.saturating_add(4);
        }
    }
    let value = match rice.k {
        0 => quotient,
        k if k <= MAX_K => quotient.wrapping_shl(k) | reader.read_bits(k)?,
        _ => return Err(too_many_bits()),
    };
    rice.sum = rice.sum.wrapping_add(value).wrapping_sub(rice.sum.wrapping_add(8) >> 4);
    let low = if rice.k == 0 { 0 } else { 1 << (rice.k + 4) };
    if rice.sum < low {
        rice.k -= 1;
    } else if rice.sum >= 1 << (rice.k + 5) && rice.k < 24 {
        rice.k += 1;
    }
    Ok(to_signed(value))
}
