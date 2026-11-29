//! Blocs DSD de WavPack 5 (`ID_DSD_BLOCK`) : octets bruts (mode 0), modèle d'octets selon
//! l'historique et codeur d'intervalle (mode 1, « fast »), ou prédiction de chaque bit par
//! des filtres et codeur d'intervalle binaire (mode 3, « high »). Un octet de sortie porte
//! huit bits DSD, le premier dans le bit de poids fort. La somme de contrôle est celle de
//! l'en-tête : `crc = crc · 3 + octet`, dans l'ordre entrelacé.

use crate::decoder::invalid_data;
use std::io;

/// Décode un bloc d'un ou deux canaux : `left`, et `right` en stéréo, de `left.len()` octets.
/// Renvoie la somme de contrôle des octets produits.
pub(crate) fn decode_dsd_block(content: &[u8], left: &mut [u8], right: Option<&mut [u8]>) -> io::Result<u32> {
    let [_power, mode, data @ ..] = content else {
        return Err(invalid_data("Bloc DSD WavPack trop court"));
    };
    match mode {
        0 => decode_raw(data, left, right),
        1 => decode_fast(data, left, right),
        3 => decode_high(data, left, right),
        _ => Err(invalid_data("Mode DSD WavPack inconnu")),
    }
}

#[inline(always)]
fn checksum(crc: u32, byte: u8) -> u32 {
    crc.wrapping_mul(3).wrapping_add(u32::from(byte))
}

fn decode_raw(data: &[u8], left: &mut [u8], right: Option<&mut [u8]>) -> io::Result<u32> {
    let mut crc = u32::MAX;
    match right {
        None => {
            let bytes = data.get(..left.len()).ok_or_else(|| invalid_data("Bloc DSD WavPack tronqué"))?;
            left.copy_from_slice(bytes);
            for &byte in bytes {
                crc = checksum(crc, byte);
            }
        }
        Some(right) => {
            let bytes = data.get(..left.len() * 2).ok_or_else(|| invalid_data("Bloc DSD WavPack tronqué"))?;
            for ((pair, l), r) in bytes.as_chunks::<2>().0.iter().zip(left.iter_mut()).zip(right.iter_mut()) {
                *l = pair[0];
                *r = pair[1];
                crc = checksum(checksum(crc, pair[0]), pair[1]);
            }
        }
    }
    Ok(crc)
}

/// Codeur d'intervalle commun aux modes 1 et 3 : valeur et bornes sur 32 bits.
struct RangeDecoder<'a> {
    data: &'a [u8],
    next: usize,
    value: u32,
    low: u32,
    high: u32,
}

impl<'a> RangeDecoder<'a> {
    fn new(data: &'a [u8]) -> io::Result<Self> {
        let bytes = data.get(..4).ok_or_else(|| invalid_data("Bloc DSD WavPack tronqué"))?;
        Ok(Self { data, next: 4, value: u32::from_be_bytes(bytes.try_into().unwrap()), low: 0, high: u32::MAX })
    }

    /// Les octets de poids fort des bornes coïncident : ils sont acquis, on décale.
    #[inline(always)]
    fn normalize(&mut self) {
        while (self.high ^ self.low) & 0xFF00_0000 == 0 && self.next < self.data.len() {
            self.value = (self.value << 8) | u32::from(self.data[self.next]);
            self.next += 1;
            self.high = (self.high << 8) | 0xFF;
            self.low <<= 8;
        }
    }
}

/// Octets de table par case d'historique, au plus.
const MAX_BYTES_PER_BIN: usize = 1280;
const MAX_HISTORY_BITS: u8 = 5;

/// Mode 1 : chaque octet est tiré d'une distribution choisie par l'octet précédent du canal.
fn decode_fast(data: &[u8], left: &mut [u8], mut right: Option<&mut [u8]>) -> io::Result<u32> {
    let truncated = || invalid_data("Bloc DSD WavPack tronqué");
    let (&history_bits, data) = data.split_first().ok_or_else(truncated)?;
    if history_bits > MAX_HISTORY_BITS {
        return Err(invalid_data("Historique DSD WavPack invalide"));
    }
    let bins = 1usize << history_bits;
    let (&max_probability, mut data) = data.split_first().ok_or_else(truncated)?;
    let mut probabilities = vec![[0u8; 256]; bins];
    if max_probability < 0xFF {
        // Probabilités compressées : une valeur au-delà du maximum code une suite de zéros.
        let flat = probabilities.as_flattened_mut();
        let mut filled = 0;
        while filled < flat.len() {
            let Some((&code, rest)) = data.split_first() else { break };
            data = rest;
            if code > max_probability {
                let zeros = usize::from(code - max_probability).min(flat.len() - filled);
                filled += zeros;
            } else if code != 0 {
                flat[filled] = code;
                filled += 1;
            } else {
                break;
            }
        }
        if filled < flat.len() {
            return Err(invalid_data("Probabilités DSD WavPack incomplètes"));
        }
        if let Some((&terminator, rest)) = data.split_first() {
            if terminator != 0 {
                return Err(invalid_data("Probabilités DSD WavPack invalides"));
            }
            data = rest;
        }
    } else {
        let size = bins * 256;
        if data.len() <= size {
            return Err(truncated());
        }
        probabilities.as_flattened_mut().copy_from_slice(&data[..size]);
        data = &data[size..];
    }

    // Sommes cumulées et table inverse (indice → octet) de chaque case.
    let mut summed = vec![[0u32; 256]; bins];
    let mut lookup_start = vec![usize::MAX; bins];
    let mut lookup = Vec::new();
    for (bin, values) in probabilities.iter().enumerate() {
        let mut sum = 0u32;
        for (total, &probability) in summed[bin].iter_mut().zip(values) {
            sum += u32::from(probability);
            *total = sum;
        }
        if sum > 0 {
            lookup_start[bin] = lookup.len();
            for (byte, &probability) in values.iter().enumerate() {
                lookup.extend(std::iter::repeat_n(byte as u8, usize::from(probability)));
            }
            if lookup.len() > bins * MAX_BYTES_PER_BIN {
                return Err(invalid_data("Probabilités DSD WavPack invalides"));
            }
        }
    }

    let mut range = RangeDecoder::new(data)?;
    let stereo = right.is_some();
    let mut crc = u32::MAX;
    let (mut p0, mut p1) = (0usize, 0usize);
    let total = left.len() * if stereo { 2 } else { 1 };
    for index in 0..total {
        let sum = summed[p0][255];
        if sum == 0 {
            return Err(invalid_data("Probabilités DSD WavPack nulles"));
        }
        let mut mult = (range.high - range.low) / sum;
        if mult == 0 {
            if range.data.len() - range.next >= 4 {
                range.value = u32::from_be_bytes(range.data[range.next..range.next + 4].try_into().unwrap());
                range.next += 4;
            }
            range.low = 0;
            range.high = u32::MAX;
            mult = range.high / sum;
        }
        let position = range.value.wrapping_sub(range.low) / mult;
        if position >= sum {
            return Err(invalid_data("Données DSD WavPack incohérentes"));
        }
        let code = lookup[lookup_start[p0] + position as usize];
        if code != 0 {
            range.low = range.low.wrapping_add(summed[p0][usize::from(code) - 1].wrapping_mul(mult));
        }
        range.high = range.low.wrapping_add(u32::from(probabilities[p0][usize::from(code)]).wrapping_mul(mult)).wrapping_sub(1);
        crc = checksum(crc, code);
        let history = usize::from(code) & (bins - 1);
        match right.as_deref_mut() {
            None => {
                left[index] = code;
                p0 = history;
            }
            Some(right) => {
                if index & 1 == 0 {
                    left[index / 2] = code;
                } else {
                    right[index / 2] = code;
                }
                p0 = p1;
                p1 = history;
            }
        }
        range.normalize();
    }
    Ok(crc)
}

const PTABLE_BINS: usize = 256;
const UP: i32 = 0x0100_00FE;
const DOWN: i32 = 0x0001_0000;
const DECAY: u32 = 8;
const PRECISION: u32 = 20;
const VALUE_ONE: i32 = 1 << PRECISION;
const PRECISION_USE: u32 = 12;
const RATE_S: u8 = 20;

/// Probabilités initiales du mode 3, symétriques autour du milieu.
fn init_ptable(rate_i: i32, rate_s: i32) -> [i32; PTABLE_BINS] {
    let mut table = [0i32; PTABLE_BINS];
    let mut value = 0x0080_8000i32;
    let mut rate = rate_i << 8;
    for _ in 0..(rate + 128) >> 8 {
        value += (DOWN - value) >> DECAY;
    }
    for index in 0..PTABLE_BINS / 2 {
        table[index] = value;
        table[PTABLE_BINS - 1 - index] = 0x0100_FFFF - value;
        if value > 0x0001_0000 {
            rate += (rate * rate_s + 128) >> 8;
            for _ in 0..(rate + 64) >> 7 {
                value += (DOWN - value) >> DECAY;
            }
        }
    }
    table
}

/// Filtres de prédiction d'un canal (mode 3).
#[derive(Clone, Copy, Default)]
struct Filters {
    value: i32,
    filter0: i32,
    filter1: i32,
    filter2: i32,
    filter3: i32,
    filter4: i32,
    filter5: i32,
    filter6: i32,
    factor: i32,
    byte: u32,
}

impl Filters {
    #[inline(always)]
    fn predict(&self) -> i32 {
        self.filter1.wrapping_sub(self.filter5).wrapping_add(self.filter6.wrapping_mul(self.factor) >> 2)
    }

    /// Décode un bit et fait évoluer les filtres.
    #[inline(always)]
    fn decode_bit(&mut self, range: &mut RangeDecoder, ptable: &mut [i32; PTABLE_BINS]) {
        let entry = &mut ptable[((self.value >> (PRECISION - PRECISION_USE)) & 0xFF) as usize];
        let split = range.low.wrapping_add(((range.high.wrapping_sub(range.low)) >> 8).wrapping_mul((*entry >> 16) as u32));
        if range.value <= split {
            range.high = split;
            *entry += (UP - *entry) >> DECAY;
            self.filter0 = -1;
        } else {
            range.low = split.wrapping_add(1);
            *entry += (DOWN - *entry) >> DECAY;
            self.filter0 = 0;
        }
        range.normalize();
        self.value = self.value.wrapping_add(self.filter6.wrapping_shl(3));
        self.byte = (self.byte << 1) | (self.filter0 & 1) as u32;
        self.factor = self.factor.wrapping_add(
            ((self.value ^ self.filter0) >> 31 | 1) & ((self.value ^ self.value.wrapping_sub(self.filter6.wrapping_shl(4))) >> 31),
        );
        self.filter1 += ((self.filter0 & VALUE_ONE) - self.filter1) >> 6;
        self.filter2 += ((self.filter0 & VALUE_ONE) - self.filter2) >> 4;
        self.filter3 += (self.filter2 - self.filter3) >> 4;
        self.filter4 += (self.filter3 - self.filter4) >> 4;
        self.value = (self.filter4 - self.filter5) >> 4;
        self.filter5 += self.value;
        self.filter6 += (self.value - self.filter6) >> 3;
        self.value = self.predict();
    }

    /// Fin d'octet : le facteur décroît légèrement.
    #[inline(always)]
    fn finish_byte(&mut self) -> u8 {
        self.factor -= (self.factor + 512) >> 10;
        self.byte as u8
    }
}

/// Mode 3 : chaque bit est prédit par une cascade de filtres passe-bas.
fn decode_high(data: &[u8], left: &mut [u8], right: Option<&mut [u8]>) -> io::Result<u32> {
    let stereo = right.is_some();
    let channels = if stereo { 2 } else { 1 };
    if data.len() < 2 + 7 * channels + 4 {
        return Err(invalid_data("Bloc DSD WavPack tronqué"));
    }
    let (rate_i, rate_s) = (data[0], data[1]);
    if rate_s != RATE_S {
        return Err(invalid_data("Paramètre DSD WavPack invalide"));
    }
    let mut ptable = init_ptable(i32::from(rate_i), i32::from(rate_s));
    let mut filters = [Filters::default(); 2];
    for (channel, bytes) in filters[..channels].iter_mut().zip(data[2..].as_chunks::<7>().0) {
        channel.filter1 = i32::from(bytes[0]) << (PRECISION - 8);
        channel.filter2 = i32::from(bytes[1]) << (PRECISION - 8);
        channel.filter3 = i32::from(bytes[2]) << (PRECISION - 8);
        channel.filter4 = i32::from(bytes[3]) << (PRECISION - 8);
        channel.filter5 = i32::from(bytes[4]) << (PRECISION - 8);
        channel.factor = i32::from(i16::from_le_bytes([bytes[5], bytes[6]]));
    }
    let mut range = RangeDecoder::new(&data[2 + 7 * channels..])?;
    let mut crc = u32::MAX;
    match right {
        None => {
            let [channel, _] = &mut filters;
            for output in left.iter_mut() {
                channel.value = channel.predict();
                for _ in 0..8 {
                    channel.decode_bit(&mut range, &mut ptable);
                }
                *output = channel.finish_byte();
                crc = checksum(crc, *output);
            }
        }
        Some(right) => {
            let [first, second] = &mut filters;
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                first.value = first.predict();
                second.value = second.predict();
                for _ in 0..8 {
                    first.decode_bit(&mut range, &mut ptable);
                    second.decode_bit(&mut range, &mut ptable);
                }
                *l = first.finish_byte();
                crc = checksum(crc, *l);
                *r = second.finish_byte();
                crc = checksum(crc, *r);
            }
        }
    }
    Ok(crc)
}
