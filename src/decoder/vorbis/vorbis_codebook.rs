//! Livres de codes Vorbis (Vorbis I, section 3) : longueurs, mots de code canoniques,
//! table de décodage rapide et vecteurs de quantification (recherche de type 1 ou 2).

use super::vorbis_bit_reader::VorbisBitReader;
use crate::decoder::invalid_data;
use std::io;

/// Bits résolus par la table directe ; les codes plus longs passent par une dichotomie.
const FAST_BITS: u32 = 10;
/// Bornes de Symphonia : au-delà, livre refusé (mémoire bornée).
const MAX_ENTRIES: u32 = 128 * 1024;
const MAX_DIMENSIONS: u32 = 32;

pub(crate) fn ilog(value: u32) -> u32 {
    32 - value.leading_zeros()
}

/// Flottant Vorbis : mantisse de 21 bits, exposant biaisé de 10 bits, signe.
pub(crate) fn float32_unpack(value: u32) -> f32 {
    let mantissa = f64::from(value & 0x1F_FFFF);
    let exponent = ((value & 0x7FE0_0000) >> 21) as i32 - 788;
    let magnitude = (mantissa * 2f64.powi(exponent)) as f32;
    if value & 0x8000_0000 != 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// Plus grand `r` tel que `r^dimensions <= entries`.
pub(crate) fn lookup1_values(entries: u32, dimensions: u32) -> u32 {
    let power = |root: u64| root.checked_pow(dimensions).unwrap_or(u64::MAX);
    let entries64 = u64::from(entries);
    let mut root = (f64::from(entries).powf(1.0 / f64::from(dimensions)).floor() as u64).min(entries64);
    while root > 0 && power(root) > entries64 {
        root -= 1;
    }
    while power(root + 1) <= entries64 {
        root += 1;
    }
    root as u32
}

/// Mots de code canoniques (poids fort d'abord) attribués dans l'ordre des entrées.
/// Renvoie `None` pour un arbre sur- ou sous-spécifié.
pub(crate) fn assign_codewords(lengths: &[u8]) -> Option<Vec<u32>> {
    // `next[len]` : prochain mot libre de cette longueur.
    let mut next = [0u32; 33];
    let mut words = Vec::with_capacity(lengths.len());
    for &length in lengths {
        let length = usize::from(length);
        if length == 0 {
            words.push(0);
            continue;
        }
        let mut word = next[length];
        if length < 32 && word >> length != 0 {
            return None;
        }
        words.push(word);
        // Le nœud pris : les marqueurs plus courts passent à la branche suivante.
        for index in (1..=length).rev() {
            if next[index] & 1 != 0 {
                if index == 1 {
                    next[1] += 1;
                } else {
                    next[index] = next[index - 1] << 1;
                }
                break;
            }
            next[index] += 1;
        }
        // Les marqueurs plus longs pendaient sous le nœud pris : les rattacher au nouveau.
        for index in length + 1..33 {
            if next[index] >> 1 == word {
                word = next[index];
                next[index] = next[index - 1] << 1;
            } else {
                break;
            }
        }
    }
    let underspecified = (1..33).any(|index| next[index] & (u32::MAX >> (32 - index)) != 0);
    (!underspecified).then_some(words)
}

pub(crate) struct VorbisCodebook {
    dimensions: usize,
    fast_bits: u32,
    /// Indexée par les prochains bits : `(entrée << 6) | longueur`, 0 pour un code long.
    fast: Vec<u32>,
    /// Codes longs : (mot cadré à gauche sur 32 bits, entrée, longueur), triés.
    long: Vec<(u32, u32, u32)>,
    /// `dimensions` valeurs par entrée ; vide sans quantification vectorielle.
    values: Vec<f32>,
}

impl VorbisCodebook {
    pub(crate) fn read(reader: &mut VorbisBitReader<'_>) -> io::Result<Self> {
        if reader.read(24)? != 0x56_4342 {
            return Err(invalid_data("Synchronisation de livre Vorbis absente"));
        }
        let dimensions = reader.read(16)?;
        let entries = reader.read(24)?;
        if dimensions == 0 || dimensions > MAX_DIMENSIONS {
            return Err(invalid_data("Dimension de livre Vorbis invalide"));
        }
        if entries > MAX_ENTRIES {
            return Err(invalid_data("Livre Vorbis trop grand"));
        }
        let mut lengths = vec![0u8; entries as usize];
        if !reader.read_bool()? {
            let sparse = reader.read_bool()?;
            for length in &mut lengths {
                if !sparse || reader.read_bool()? {
                    *length = reader.read(5)? as u8 + 1;
                }
            }
        } else {
            let mut length = reader.read(5)? + 1;
            let mut entry = 0;
            loop {
                let count = reader.read(ilog(entries - entry))?;
                if count > entries - entry || (count > 0 && length > 32) {
                    return Err(invalid_data("Longueurs de livre Vorbis incohérentes"));
                }
                lengths[entry as usize..(entry + count) as usize].fill(length as u8);
                entry += count;
                length += 1;
                if entry == entries {
                    break;
                }
            }
        }

        let lookup = reader.read(4)?;
        let values = match lookup {
            0 => Vec::new(),
            1 | 2 => {
                let minimum = float32_unpack(reader.read(32)?);
                let delta = float32_unpack(reader.read(32)?);
                let value_bits = reader.read(4)? + 1;
                let sequence = reader.read_bool()?;
                let count = if lookup == 1 {
                    lookup1_values(entries, dimensions)
                } else {
                    entries * dimensions
                };
                if u64::from(count) * u64::from(value_bits) > reader.remaining() {
                    return Err(invalid_data("Table de livre Vorbis tronquée"));
                }
                let mut multiplicands = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    multiplicands.push(reader.read(value_bits)? as f32);
                }
                vector_values(
                    &multiplicands,
                    minimum,
                    delta,
                    sequence,
                    lookup,
                    entries,
                    dimensions,
                )
            }
            _ => return Err(invalid_data("Type de recherche de livre Vorbis invalide")),
        };
        Self::build(&lengths, dimensions as usize, values)
    }

    fn build(lengths: &[u8], dimensions: usize, values: Vec<f32>) -> io::Result<Self> {
        let used: Vec<(u32, u8)> = lengths
            .iter()
            .enumerate()
            .filter(|(_, length)| **length > 0)
            .map(|(entry, &length)| (entry as u32, length))
            .collect();
        // Entrée unique de longueur 1 : les deux valeurs du bit la désignent (comme Symphonia).
        let codes: Vec<(u32, u32, u32)> = if used.len() == 1 && used[0].1 == 1 {
            vec![(0, used[0].0, 1), (1, used[0].0, 1)]
        } else {
            let used_lengths: Vec<u8> = used.iter().map(|&(_, length)| length).collect();
            let words = assign_codewords(&used_lengths)
                .ok_or_else(|| invalid_data("Arbre de livre Vorbis invalide"))?;
            used.iter()
                .zip(words)
                .map(|(&(entry, length), word)| (word, entry, u32::from(length)))
                .collect()
        };
        let max_length = codes.iter().map(|&(_, _, length)| length).max().unwrap_or(0);
        let fast_bits = max_length.min(FAST_BITS);
        let mut fast = vec![0u32; 1 << fast_bits];
        let mut long = Vec::new();
        for &(word, entry, length) in &codes {
            if length <= fast_bits {
                // Lecture poids faible d'abord : le mot apparaît renversé.
                let reversed = (word.reverse_bits() >> (32 - length)) as usize;
                let packed = (entry << 6) | length;
                for fill in 0..1usize << (fast_bits - length) {
                    fast[reversed | (fill << length)] = packed;
                }
            } else {
                long.push((word << (32 - length), entry, length));
            }
        }
        long.sort_unstable_by_key(|&(word, _, _)| word);
        Ok(Self {
            dimensions,
            fast_bits,
            fast,
            long,
            values,
        })
    }

    pub(crate) fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// Décode une entrée.
    #[inline(always)]
    pub(crate) fn decode(&self, reader: &mut VorbisBitReader<'_>) -> io::Result<u32> {
        let packed = self.fast[reader.peek(self.fast_bits) as usize];
        if packed != 0 {
            reader.consume(packed & 63)?;
            return Ok(packed >> 6);
        }
        self.decode_long(reader)
    }

    #[inline(never)]
    fn decode_long(&self, reader: &mut VorbisBitReader<'_>) -> io::Result<u32> {
        let stream = reader.peek(32).reverse_bits();
        let index = self.long.partition_point(|&(word, _, _)| word <= stream);
        let Some(&(word, entry, length)) = index.checked_sub(1).and_then(|index| self.long.get(index)) else {
            return Err(invalid_data("Mot de code Vorbis inconnu"));
        };
        if u64::from(stream - word) >= 1u64 << (32 - length) {
            return Err(invalid_data("Mot de code Vorbis inconnu"));
        }
        reader.consume(length)?;
        Ok(entry)
    }

    /// Décode une entrée et renvoie son vecteur.
    #[inline(always)]
    pub(crate) fn decode_vector(&self, reader: &mut VorbisBitReader<'_>) -> io::Result<&[f32]> {
        let entry = self.decode(reader)? as usize;
        let start = entry * self.dimensions;
        self.values
            .get(start..start + self.dimensions)
            .ok_or_else(|| invalid_data("Livre Vorbis sans quantification vectorielle"))
    }
}

fn vector_values(
    multiplicands: &[f32],
    minimum: f32,
    delta: f32,
    sequence: bool,
    lookup: u32,
    entries: u32,
    dimensions: u32,
) -> Vec<f32> {
    let dimensions = dimensions as usize;
    let mut values = vec![0.0; entries as usize * dimensions];
    let count = multiplicands.len() as u64;
    for (entry, vector) in values.chunks_exact_mut(dimensions).enumerate() {
        let mut last = 0.0;
        let mut divisor = 1u64;
        for (dimension, value) in vector.iter_mut().enumerate() {
            let offset = if lookup == 1 {
                ((entry as u64 / divisor) % count) as usize
            } else {
                entry * dimensions + dimension
            };
            *value = multiplicands[offset] * delta + minimum + last;
            if sequence {
                last = *value;
            }
            divisor = divisor.saturating_mul(count);
        }
    }
    values
}

#[cfg(test)]
#[path = "vorbis_codebook_tests.rs"]
mod tests;
