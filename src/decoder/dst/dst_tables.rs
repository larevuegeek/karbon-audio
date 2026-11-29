//! Coefficients des filtres de prédiction et tables de probabilité d'une trame DST
//! (ISO/IEC 14496-3, sous-partie 10, « Filter Coef Sets » et « Probability Tables »).
//! Chaque table : longueur, puis valeurs brutes ou codées (prédiction d'ordre 1 à 3 des
//! valeurs précédentes et résidu de Rice signé).

use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Paramètres de codage d'une famille de tables.
pub(crate) struct DstTableCoding {
    /// Coefficients de prédiction des méthodes 0 à 2 (ordres 1 à 3), en 8e, tirés de la
    /// norme : la valeur prédite est −Σ c[k]·v[n−1−k] / 8, arrondie.
    pub prediction: [[i32; 3]; 3],
    /// Bits de la longueur (codée moins un).
    pub length_bits: u32,
    /// Bits d'une valeur brute.
    pub value_bits: u32,
    /// Valeurs brutes signées (filtres) ou non signées décalées de un (probabilités).
    pub signed: bool,
    pub min: i32,
    pub max: i32,
}

impl DstTableCoding {
    pub(crate) const fn max_length(&self) -> usize {
        1 << self.length_bits
    }
}

/// Filtres : 1 à 128 coefficients de 9 bits signés. Les valeurs prédites sortant de ces
/// 9 bits restent admises tant qu'elles tiennent sur 16 bits, comme la référence.
pub(crate) const DST_FILTER_CODING: DstTableCoding = DstTableCoding {
    // v[n−1] ; 2v[n−1] − v[n−2] ; (9v[n−1] + 5v[n−2] − 6v[n−3]) / 8.
    prediction: [[-8, 0, 0], [-16, 8, 0], [-9, -5, 6]],
    length_bits: 7,
    value_bits: 9,
    signed: true,
    min: i16::MIN as i32,
    max: i16::MAX as i32,
};

/// Probabilités : 1 à 64 entrées de 1 à 128 (en 256e).
pub(crate) const DST_PTABLE_CODING: DstTableCoding = DstTableCoding {
    // v[n−1] ; 2v[n−1] − v[n−2] ; 3v[n−1] − 3v[n−2] + v[n−3].
    prediction: [[-8, 0, 0], [-16, 8, 0], [-24, 24, -8]],
    length_bits: 6,
    value_bits: 7,
    signed: false,
    min: 1,
    max: 128,
};

/// Quotient de Rice au-delà duquel la trame est jugée corrompue.
const MAX_RICE_QUOTIENT: u32 = 1 << 16;

fn read_raw(reader: &mut BitReader, coding: &DstTableCoding) -> io::Result<i32> {
    if coding.signed {
        reader.read_signed(coding.value_bits)
    } else {
        Ok(reader.read_bits(coding.value_bits)? as i32 + 1)
    }
}

/// Résidu de Rice signé : quotient unaire (zéros puis un 1), `parameter` bits de reste,
/// puis un bit de signe si la valeur n'est pas nulle.
fn read_residual(reader: &mut BitReader, parameter: u32) -> io::Result<i32> {
    let quotient = reader.read_unary()?;
    if quotient > MAX_RICE_QUOTIENT {
        return Err(invalid_data("Résidu DST trop grand"));
    }
    let value = ((quotient << parameter) | reader.read_bits(parameter)?) as i32;
    Ok(if value != 0 && reader.read_bit()? { -value } else { value })
}

/// Lit une table dans `values` (au moins `coding.max_length()` éléments) ; renvoie sa longueur.
pub(crate) fn read_dst_table(
    reader: &mut BitReader,
    coding: &DstTableCoding,
    values: &mut [i32],
) -> io::Result<usize> {
    let length = reader.read_bits(coding.length_bits)? as usize + 1;
    if !reader.read_bit()? {
        for value in &mut values[..length] {
            *value = read_raw(reader, coding)?;
        }
        return Ok(length);
    }
    let method = reader.read_bits(2)? as usize;
    if method == 3 {
        return Err(invalid_data("Codage de table DST réservé"));
    }
    // Les premières valeurs, brutes, amorcent la prédiction (même au-delà de la longueur).
    for value in &mut values[..=method] {
        *value = read_raw(reader, coding)?;
    }
    let parameter = reader.read_bits(3)?;
    let coefficients = &coding.prediction[method][..=method];
    for index in method + 1..length {
        let prediction: i32 = coefficients
            .iter()
            .enumerate()
            .map(|(order, &coefficient)| coefficient * values[index - order - 1])
            .sum();
        let value = read_residual(reader, parameter)? - ((prediction + 4) >> 3);
        if value < coding.min || value > coding.max {
            return Err(invalid_data("Valeur de table DST hors limites"));
        }
        values[index] = value;
    }
    Ok(length)
}
