//! Livres de Huffman AAC côté encodeur : coût exact en bits d'une bande quantifiée et
//! écriture de ses mots (ISO/IEC 14496-3, 4.6.3). Mêmes tables que le décodeur.

use crate::decoder::aac::aac_huffman_tables::{
    SCALEFACTOR, SPECTRUM_1, SPECTRUM_2, SPECTRUM_3, SPECTRUM_4, SPECTRUM_5, SPECTRUM_6, SPECTRUM_7, SPECTRUM_8,
    SPECTRUM_9, SPECTRUM_10, SPECTRUM_11,
};
use crate::util::bit_writer::BitWriter;

/// Bande à zéro : rien n'est écrit.
pub(super) const ZERO_BOOK: u8 = 0;
/// Livre à échappement (valeurs jusqu'à 8191).
pub(super) const ESC_BOOK: u8 = 11;
/// Coût d'un livre interdit pour une bande (valeur trop grande, bande non nulle en livre 0).
pub(super) const FORBIDDEN: u32 = u32::MAX / 4;

const BOOKS: [&[u32]; 11] = [
    &SPECTRUM_1,
    &SPECTRUM_2,
    &SPECTRUM_3,
    &SPECTRUM_4,
    &SPECTRUM_5,
    &SPECTRUM_6,
    &SPECTRUM_7,
    &SPECTRUM_8,
    &SPECTRUM_9,
    &SPECTRUM_10,
    &SPECTRUM_11,
];

/// Plus grande valeur absolue de chaque livre (livre 11 : avec échappement).
const LARGEST: [i32; 12] = [0, 1, 1, 2, 2, 4, 4, 7, 7, 12, 12, 8191];

#[inline(always)]
fn length(entry: u32) -> u32 {
    entry >> 24
}

#[inline(always)]
fn word(entry: u32) -> u32 {
    entry & 0x00FF_FFFF
}

/// Les livres 3, 4 et 7 à 11 codent des amplitudes, suivies d'un bit de signe par valeur
/// non nulle.
#[inline(always)]
fn unsigned(book: u8) -> bool {
    matches!(book, 3 | 4 | 7..=11)
}

/// Valeurs par mot : quatre pour les livres 1 à 4, deux ensuite.
#[inline(always)]
pub(super) fn tuple(book: u8) -> usize {
    if book <= 4 { 4 } else { 2 }
}

/// Index normatif d'un mot (inverse du dépaquetage du décodeur).
#[inline(always)]
fn index(book: u8, values: &[i32]) -> usize {
    let (base, offset, magnitude) = match book {
        1 | 2 => (3, 1, false),
        3 | 4 => (3, 0, true),
        5 | 6 => (9, 4, false),
        7 | 8 => (8, 0, true),
        9 | 10 => (13, 0, true),
        _ => (17, 0, true),
    };
    values.iter().fold(0usize, |acc, &value| {
        let value = if magnitude { value.unsigned_abs().min(16) as i32 } else { value + offset };
        acc * base + value as usize
    })
}

/// Bits d'une séquence d'échappement (valeur ≥ 16) : N - 4 uns, un zéro, N bits.
#[inline(always)]
fn escape_bits(magnitude: u32) -> u32 {
    if magnitude < 16 {
        return 0;
    }
    let n = 31 - magnitude.leading_zeros();
    2 * n - 3
}

/// Coût en bits de `values` (une bande) dans `book`, `FORBIDDEN` si le livre ne peut pas
/// les coder.
pub(super) fn band_bits(book: u8, values: &[i32]) -> u32 {
    let largest = values.iter().map(|value| value.unsigned_abs()).max().unwrap_or(0) as i32;
    if book == ZERO_BOOK {
        return if largest == 0 { 0 } else { FORBIDDEN };
    }
    if largest > LARGEST[usize::from(book)] {
        return FORBIDDEN;
    }
    let table = BOOKS[usize::from(book) - 1];
    let mut bits = 0;
    for chunk in values.chunks_exact(tuple(book)) {
        bits += length(table[index(book, chunk)]);
        if unsigned(book) {
            bits += chunk.iter().filter(|&&value| value != 0).count() as u32;
        }
        if book == ESC_BOOK {
            bits += chunk.iter().map(|value| escape_bits(value.unsigned_abs())).sum::<u32>();
        }
    }
    bits
}

/// Écrit `values` (une bande) dans `book` : mots, signes, échappements.
pub(super) fn write_band(writer: &mut BitWriter, book: u8, values: &[i32]) {
    let table = BOOKS[usize::from(book) - 1];
    for chunk in values.chunks_exact(tuple(book)) {
        let entry = table[index(book, chunk)];
        writer.write(word(entry), length(entry));
        if unsigned(book) {
            for &value in chunk.iter().filter(|&&value| value != 0) {
                writer.write(u32::from(value < 0), 1);
            }
        }
        if book == ESC_BOOK {
            for &value in chunk {
                write_escape(writer, value.unsigned_abs());
            }
        }
    }
}

fn write_escape(writer: &mut BitWriter, magnitude: u32) {
    if magnitude < 16 {
        return;
    }
    let n = 31 - magnitude.leading_zeros();
    // N - 4 uns puis un zéro, puis les N bits de poids faible de la valeur.
    writer.write(((1u32 << (n - 4)) - 1) << 1, n - 3);
    writer.write(magnitude - (1 << n), n);
}

/// Bits de l'écart entre deux facteurs d'échelle (-60 à 60).
#[inline(always)]
pub(super) fn scalefactor_bits(delta: i32) -> u32 {
    length(SCALEFACTOR[(delta + 60) as usize])
}

pub(super) fn write_scalefactor(writer: &mut BitWriter, delta: i32) {
    let entry = SCALEFACTOR[(delta + 60) as usize];
    writer.write(word(entry), length(entry));
}
