//! Sous-trames FLAC (RFC 9639, section 9.2) : constante, verbatim, prédicteurs fixes et LPC.
//! Les échantillons tiennent dans un `i32` jusqu'à 32 bits. Seul le canal « side » d'un flux
//! 32 bits demande 33 bits : il passe par la variante `i64`, rare et non optimisée.

use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Entier de destination : `i32` dans le cas courant, `i64` pour le canal side sur 33 bits.
pub(crate) trait FlacSample: Copy + Default {
    fn from_i64(value: i64) -> Self;
    fn to_i64(self) -> i64;
    fn wrapping_add(self, other: Self) -> Self;
    fn wrapping_sub(self, other: Self) -> Self;
    fn wrapping_mul_small(self, factor: i32) -> Self;
    fn shift_left(self, count: u32) -> Self;
    /// Accès direct aux `i32` pour les boucles LPC spécialisées ; `None` pour `i64`.
    fn as_narrow(samples: &mut [Self]) -> Option<&mut [i32]>;
}

impl FlacSample for i32 {
    #[inline(always)]
    fn from_i64(value: i64) -> Self {
        value as i32
    }
    #[inline(always)]
    fn to_i64(self) -> i64 {
        i64::from(self)
    }
    #[inline(always)]
    fn wrapping_add(self, other: Self) -> Self {
        i32::wrapping_add(self, other)
    }
    #[inline(always)]
    fn wrapping_sub(self, other: Self) -> Self {
        i32::wrapping_sub(self, other)
    }
    #[inline(always)]
    fn wrapping_mul_small(self, factor: i32) -> Self {
        i32::wrapping_mul(self, factor)
    }
    #[inline(always)]
    fn shift_left(self, count: u32) -> Self {
        i32::wrapping_shl(self, count)
    }
    #[inline(always)]
    fn as_narrow(samples: &mut [Self]) -> Option<&mut [i32]> {
        Some(samples)
    }
}

impl FlacSample for i64 {
    fn from_i64(value: i64) -> Self {
        value
    }
    fn to_i64(self) -> i64 {
        self
    }
    fn wrapping_add(self, other: Self) -> Self {
        i64::wrapping_add(self, other)
    }
    fn wrapping_sub(self, other: Self) -> Self {
        i64::wrapping_sub(self, other)
    }
    fn wrapping_mul_small(self, factor: i32) -> Self {
        i64::wrapping_mul(self, i64::from(factor))
    }
    fn shift_left(self, count: u32) -> Self {
        i64::wrapping_shl(self, count)
    }
    fn as_narrow(_samples: &mut [Self]) -> Option<&mut [i32]> {
        None
    }
}

fn read_sample<S: FlacSample>(reader: &mut BitReader, bits: u32) -> io::Result<S> {
    if bits <= 32 {
        Ok(S::from_i64(i64::from(reader.read_signed(bits)?)))
    } else {
        let value = reader.read_bits_u64(bits)?;
        Ok(S::from_i64(((value << (64 - bits)) as i64) >> (64 - bits)))
    }
}

/// Décode une sous-trame de `bits` bits (perte éventuelle de bits « wasted » incluse)
/// dans `output`, dont la longueur est la taille du bloc.
pub(crate) fn decode_subframe<S: FlacSample>(
    reader: &mut BitReader,
    bits: u32,
    output: &mut [S],
) -> io::Result<()> {
    if reader.read_bit()? {
        return Err(invalid_data("Bit de remplissage de sous-trame FLAC non nul"));
    }
    let kind = reader.read_bits(6)?;
    let wasted = if reader.read_bit()? {
        reader.read_unary()? + 1
    } else {
        0
    };
    if wasted >= bits {
        return Err(invalid_data("Bits inutilisés FLAC trop nombreux"));
    }
    let bits = bits - wasted;

    match kind {
        0b000000 => {
            let value = read_sample::<S>(reader, bits)?;
            output.fill(value);
        }
        0b000001 => {
            for sample in output.iter_mut() {
                *sample = read_sample(reader, bits)?;
            }
        }
        0b001000..=0b001100 => {
            let order = (kind & 0x07) as usize;
            decode_warm_up(reader, bits, order, output)?;
            decode_residual(reader, order, output)?;
            restore_fixed(order, output);
        }
        0b100000..=0b111111 => {
            let order = (kind & 0x1F) as usize + 1;
            decode_warm_up(reader, bits, order, output)?;
            let precision = reader.read_bits(4)? + 1;
            if precision == 16 {
                return Err(invalid_data("Précision LPC FLAC invalide"));
            }
            let shift = reader.read_signed(5)?;
            if shift < 0 {
                return Err(invalid_data("Décalage LPC FLAC négatif"));
            }
            let mut coefficients = [0i32; 32];
            for coefficient in &mut coefficients[..order] {
                *coefficient = reader.read_signed(precision)?;
            }
            decode_residual(reader, order, output)?;
            restore_lpc(&coefficients[..order], precision, bits, shift as u32, output);
        }
        _ => return Err(invalid_data("Type de sous-trame FLAC réservé")),
    }

    if wasted > 0 {
        for sample in output.iter_mut() {
            *sample = sample.shift_left(wasted);
        }
    }
    Ok(())
}

fn decode_warm_up<S: FlacSample>(
    reader: &mut BitReader,
    bits: u32,
    order: usize,
    output: &mut [S],
) -> io::Result<()> {
    if order > output.len() {
        return Err(invalid_data("Ordre de prédiction FLAC supérieur au bloc"));
    }
    for sample in &mut output[..order] {
        *sample = read_sample(reader, bits)?;
    }
    Ok(())
}

/// Résidu codé Rice (RFC 9639, section 9.2.7), écrit à partir de l'indice `order`.
fn decode_residual<S: FlacSample>(
    reader: &mut BitReader,
    order: usize,
    output: &mut [S],
) -> io::Result<()> {
    let parameter_bits = match reader.read_bits(2)? {
        0 => 4,
        1 => 5,
        _ => return Err(invalid_data("Codage de résidu FLAC réservé")),
    };
    let escape = (1 << parameter_bits) - 1;
    let partition_order = reader.read_bits(4)?;
    let block_size = output.len();
    let partitions = 1usize << partition_order;
    if block_size % partitions != 0 || block_size >> partition_order < order {
        return Err(invalid_data("Partitions de résidu FLAC incohérentes"));
    }
    let partition_len = block_size >> partition_order;

    let mut start = order;
    for partition in 0..partitions {
        let end = (partition + 1) * partition_len;
        let parameter = reader.read_bits(parameter_bits)?;
        let samples = &mut output[start..end];
        if parameter == escape {
            let raw_bits = reader.read_bits(5)?;
            for sample in samples.iter_mut() {
                *sample = S::from_i64(i64::from(reader.read_signed(raw_bits)?));
            }
        } else {
            match S::as_narrow(samples) {
                Some(narrow) => reader.read_rice_signed(parameter, narrow)?,
                None => {
                    for sample in output[start..end].iter_mut() {
                        let quotient = reader.read_unary()?;
                        let remainder = reader.read_bits(parameter)?;
                        let folded = (quotient.wrapping_shl(parameter)) | remainder;
                        let value = ((folded >> 1) as i32) ^ -((folded & 1) as i32);
                        *sample = S::from_i64(i64::from(value));
                    }
                }
            }
        }
        start = end;
    }
    Ok(())
}

/// Prédicteurs fixes. L'arithmétique modulaire est exacte : le résultat final tient
/// dans l'entier de destination, même si les termes intermédiaires débordent.
fn restore_fixed<S: FlacSample>(order: usize, samples: &mut [S]) {
    if let Some(samples) = S::as_narrow(samples) {
        restore_fixed_narrow(order, samples);
        return;
    }
    restore_fixed_generic(order, samples);
}

/// Prédicteurs fixes sur `i32`, derniers échantillons gardés en registres.
fn restore_fixed_narrow(order: usize, samples: &mut [i32]) {
    match order {
        0 => {}
        1 => {
            let mut last = samples[0];
            for sample in &mut samples[1..] {
                last = sample.wrapping_add(last);
                *sample = last;
            }
        }
        2 => {
            let (mut older, mut last) = (samples[0], samples[1]);
            for sample in &mut samples[2..] {
                let value = sample.wrapping_add(last.wrapping_mul(2).wrapping_sub(older));
                *sample = value;
                older = last;
                last = value;
            }
        }
        3 => {
            let (mut s3, mut s2, mut s1) = (samples[0], samples[1], samples[2]);
            for sample in &mut samples[3..] {
                let value = sample.wrapping_add(s1.wrapping_sub(s2).wrapping_mul(3).wrapping_add(s3));
                *sample = value;
                s3 = s2;
                s2 = s1;
                s1 = value;
            }
        }
        _ => {
            let (mut s4, mut s3, mut s2, mut s1) = (samples[0], samples[1], samples[2], samples[3]);
            for sample in &mut samples[4..] {
                let value = sample.wrapping_add(
                    s1.wrapping_add(s3)
                        .wrapping_mul(4)
                        .wrapping_sub(s2.wrapping_mul(6))
                        .wrapping_sub(s4),
                );
                *sample = value;
                s4 = s3;
                s3 = s2;
                s2 = s1;
                s1 = value;
            }
        }
    }
}

fn restore_fixed_generic<S: FlacSample>(order: usize, samples: &mut [S]) {
    match order {
        0 => {}
        1 => {
            for n in 1..samples.len() {
                samples[n] = samples[n].wrapping_add(samples[n - 1]);
            }
        }
        2 => {
            for n in 2..samples.len() {
                let prediction = samples[n - 1].wrapping_mul_small(2).wrapping_sub(samples[n - 2]);
                samples[n] = samples[n].wrapping_add(prediction);
            }
        }
        3 => {
            for n in 3..samples.len() {
                let prediction = samples[n - 1]
                    .wrapping_sub(samples[n - 2])
                    .wrapping_mul_small(3)
                    .wrapping_add(samples[n - 3]);
                samples[n] = samples[n].wrapping_add(prediction);
            }
        }
        _ => {
            for n in 4..samples.len() {
                let prediction = samples[n - 1]
                    .wrapping_add(samples[n - 3])
                    .wrapping_mul_small(4)
                    .wrapping_sub(samples[n - 2].wrapping_mul_small(6))
                    .wrapping_sub(samples[n - 4]);
                samples[n] = samples[n].wrapping_add(prediction);
            }
        }
    }
}

/// Prédiction linéaire : la somme est décalée avant l'ajout du résidu, il faut donc la
/// calculer sans débordement. Si `bits + précision + log2(ordre) <= 32`, elle tient dans
/// un `i32` (comme dans libFLAC), sinon elle passe par un `i64`.
fn restore_lpc<S: FlacSample>(
    coefficients: &[i32],
    precision: u32,
    bits: u32,
    shift: u32,
    samples: &mut [S],
) {
    if let Some(samples) = S::as_narrow(samples) {
        if bits + precision + coefficients.len().ilog2() <= 32 {
            lpc_dispatch_narrow(coefficients, shift, samples);
        } else {
            lpc_dispatch_wide(coefficients, shift, samples);
        }
        return;
    }
    let order = coefficients.len();
    for n in order..samples.len() {
        let mut sum: i64 = 0;
        for (index, &coefficient) in coefficients.iter().enumerate() {
            sum = sum.wrapping_add(i64::from(coefficient).wrapping_mul(samples[n - 1 - index].to_i64()));
        }
        samples[n] = samples[n].wrapping_add(S::from_i64(sum >> shift));
    }
}

/// Spécialise la boucle pour chaque ordre : tableaux de taille fixe, déroulage par le compilateur.
macro_rules! lpc_orders {
    ($kernel:ident, $coefficients:expr, $shift:expr, $samples:expr; $($order:literal)*) => {
        match $coefficients.len() {
            $($order => $kernel::<$order>($coefficients.try_into().unwrap(), $shift, $samples),)*
            _ => unreachable!("Ordre LPC FLAC limité à 32"),
        }
    };
}

fn lpc_dispatch_narrow(coefficients: &[i32], shift: u32, samples: &mut [i32]) {
    lpc_orders!(lpc_narrow, coefficients, shift, samples;
        1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32)
}

fn lpc_dispatch_wide(coefficients: &[i32], shift: u32, samples: &mut [i32]) {
    lpc_orders!(lpc_wide, coefficients, shift, samples;
        1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32)
}

#[inline(always)]
fn reversed<const N: usize>(coefficients: &[i32; N]) -> [i32; N] {
    // Coefficient du plus ancien échantillon en premier : produit scalaire sur une fenêtre.
    let mut reversed = *coefficients;
    reversed.reverse();
    reversed
}

fn lpc_narrow<const N: usize>(coefficients: &[i32; N], shift: u32, samples: &mut [i32]) {
    let coefficients = reversed(coefficients);
    let length = samples.len();
    let mut n = N;
    while n + 1 < length {
        let window: &[i32; N] = samples[n - N..n].try_into().unwrap();
        let mut first = 0i32;
        let mut second = 0i32;
        for index in 0..N {
            let value = window[index];
            first = first.wrapping_add(coefficients[index].wrapping_mul(value));
            if index > 0 {
                second = second.wrapping_add(coefficients[index - 1].wrapping_mul(value));
            }
        }
        let value = samples[n].wrapping_add(first >> shift);
        samples[n] = value;
        second = second.wrapping_add(coefficients[N - 1].wrapping_mul(value));
        samples[n + 1] = samples[n + 1].wrapping_add(second >> shift);
        n += 2;
    }
    if n < length {
        let window: &[i32; N] = samples[n - N..n].try_into().unwrap();
        let mut sum = 0i32;
        for index in 0..N {
            sum = sum.wrapping_add(coefficients[index].wrapping_mul(window[index]));
        }
        samples[n] = samples[n].wrapping_add(sum >> shift);
    }
}

/// Deux échantillons par tour : chaque valeur de la fenêtre est lue une fois pour les deux
/// sommes, et le premier résultat passe au second par un registre, sans relecture mémoire.
fn lpc_wide<const N: usize>(coefficients: &[i32; N], shift: u32, samples: &mut [i32]) {
    let coefficients = reversed(coefficients).map(i64::from);
    let length = samples.len();
    let mut n = N;
    while n + 1 < length {
        let window: &[i32; N] = samples[n - N..n].try_into().unwrap();
        let mut first = 0i64;
        let mut second = 0i64;
        for index in 0..N {
            let value = i64::from(window[index]);
            first += coefficients[index] * value;
            if index > 0 {
                second += coefficients[index - 1] * value;
            }
        }
        let value = samples[n].wrapping_add((first >> shift) as i32);
        samples[n] = value;
        second += coefficients[N - 1] * i64::from(value);
        samples[n + 1] = samples[n + 1].wrapping_add((second >> shift) as i32);
        n += 2;
    }
    if n < length {
        let window: &[i32; N] = samples[n - N..n].try_into().unwrap();
        let mut sum = 0i64;
        for index in 0..N {
            sum += coefficients[index] * i64::from(window[index]);
        }
        samples[n] = samples[n].wrapping_add((sum >> shift) as i32);
    }
}
