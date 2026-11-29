//! Allocation des bits CELT (RFC 6716, section 4.3.3) : plafonds, interpolation entre
//! vecteurs d'allocation, bandes sautées, intensité/stéréo double et bits d'énergie fine.

use super::opus_celt_tables::{BAND_ALLOCATION, CACHE_BITS, CACHE_CAPS, CACHE_INDEX, EBANDS, LOG_N};
use super::opus_range_decoder::{BITRES, OpusRangeDecoder};

pub(crate) const BANDS: usize = 21;
const ALLOC_VECTORS: usize = 11;
const ALLOC_STEPS: u32 = 6;
pub(crate) const MAX_FINE_BITS: i32 = 8;
const FINE_OFFSET: i32 = 21;
pub(crate) const QTHETA_OFFSET: i32 = 4;
pub(crate) const QTHETA_OFFSET_TWOPHASE: i32 = 16;
const LOG2_FRAC_TABLE: [u8; 24] =
    [0, 8, 13, 16, 19, 21, 23, 24, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 34, 35, 36, 36, 37, 37];

#[inline(always)]
fn band_width(band: usize) -> i32 {
    i32::from(EBANDS[band + 1] - EBANDS[band])
}

/// Nombre de pulsations du pseudo-indice `index`.
#[inline(always)]
pub(crate) fn get_pulses(index: i32) -> i32 {
    if index < 8 { index } else { (8 + (index & 7)) << ((index >> 3) - 1) }
}

/// Coûts de la bande `band` pour la taille `lm` (≥ -1) : `cache[0]` = pseudo-indice maximal.
#[inline(always)]
pub(crate) fn pulse_cache(band: usize, lm: i32) -> &'static [u8] {
    let index = CACHE_INDEX[(lm + 1) as usize * BANDS + band].max(0) as usize;
    &CACHE_BITS[index..]
}

pub(crate) fn bits_to_pulses(band: usize, lm: i32, bits: i32) -> i32 {
    let cache = pulse_cache(band, lm);
    let mut low = 0i32;
    let mut high = i32::from(cache[0]);
    let bits = bits - 1;
    for _ in 0..6 {
        let middle = (low + high + 1) >> 1;
        if i32::from(cache[middle as usize]) >= bits {
            high = middle;
        } else {
            low = middle;
        }
    }
    let low_bits = if low == 0 { -1 } else { i32::from(cache[low as usize]) };
    if bits - low_bits <= i32::from(cache[high as usize]) - bits { low } else { high }
}

pub(crate) fn pulses_to_bits(band: usize, lm: i32, pulses: i32) -> i32 {
    if pulses == 0 { 0 } else { i32::from(pulse_cache(band, lm)[pulses as usize]) + 1 }
}

/// Plafonds d'allocation par bande (`init_caps`).
pub(crate) fn init_caps(caps: &mut [i32; BANDS], lm: usize, channels: usize) {
    for (band, cap) in caps.iter_mut().enumerate() {
        let width = band_width(band) << lm;
        let base = i32::from(CACHE_CAPS[BANDS * (2 * lm + channels - 1) + band]);
        *cap = (base + 64) * channels as i32 * width >> 2;
    }
}

/// Résultat de l'allocation.
pub(crate) struct Allocation {
    pub pulses: [i32; BANDS],
    pub fine_bits: [i32; BANDS],
    pub fine_priority: [i32; BANDS],
    pub intensity: usize,
    pub dual_stereo: bool,
    pub balance: i32,
    pub coded_bands: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_allocation(
    start: usize,
    end: usize,
    offsets: &[i32; BANDS],
    caps: &[i32; BANDS],
    trim: i32,
    total: i32,
    channels: usize,
    lm: usize,
    range: &mut OpusRangeDecoder,
) -> Allocation {
    let c = channels as i32;
    let lm_i = lm as i32;
    let mut total = total.max(0);
    let mut skip_start = start;
    let skip_reserved = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
    total -= skip_reserved;
    let mut intensity_reserved = 0;
    let mut dual_reserved = 0;
    if channels == 2 {
        intensity_reserved = i32::from(LOG2_FRAC_TABLE[end - start]);
        if intensity_reserved > total {
            intensity_reserved = 0;
        } else {
            total -= intensity_reserved;
            dual_reserved = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
            total -= dual_reserved;
        }
    }
    let mut thresh = [0i32; BANDS];
    let mut trim_offset = [0i32; BANDS];
    for j in start..end {
        let width = band_width(j);
        thresh[j] = (c << BITRES).max((3 * width << lm << BITRES) >> 4);
        trim_offset[j] =
            c * width * (trim - 5 - lm_i) * (end as i32 - j as i32 - 1) * (1 << (lm + BITRES as usize)) >> 6;
        if width << lm == 1 {
            trim_offset[j] -= c << BITRES;
        }
    }
    let vector_bits = |vector: usize, j: usize| -> i32 {
        c * band_width(j) * i32::from(BAND_ALLOCATION[vector * BANDS + j]) << lm >> 2
    };
    let mut low = 1usize;
    let mut high = ALLOC_VECTORS - 1;
    loop {
        let mut done = false;
        let mut sum = 0;
        let middle = (low + high) >> 1;
        for j in (start..end).rev() {
            let mut bits = vector_bits(middle, j);
            if bits > 0 {
                bits = (bits + trim_offset[j]).max(0);
            }
            bits += offsets[j];
            if bits >= thresh[j] || done {
                done = true;
                sum += bits.min(caps[j]);
            } else if bits >= c << BITRES {
                sum += c << BITRES;
            }
        }
        if sum > total {
            if middle == 0 {
                break;
            }
            high = middle - 1;
        } else {
            low = middle + 1;
        }
        if low > high {
            break;
        }
    }
    let high = low;
    let low = low - 1;
    let mut bits1 = [0i32; BANDS];
    let mut bits2 = [0i32; BANDS];
    for j in start..end {
        let mut b1 = vector_bits(low, j);
        let mut b2 = if high >= ALLOC_VECTORS { caps[j] } else { vector_bits(high, j) };
        if b1 > 0 {
            b1 = (b1 + trim_offset[j]).max(0);
        }
        if b2 > 0 {
            b2 = (b2 + trim_offset[j]).max(0);
        }
        if low > 0 {
            b1 += offsets[j];
        }
        b2 += offsets[j];
        if offsets[j] > 0 {
            skip_start = j;
        }
        bits1[j] = b1;
        bits2[j] = (b2 - b1).max(0);
    }
    interp_bits_to_pulses(
        start,
        end,
        skip_start,
        &bits1,
        &bits2,
        &thresh,
        caps,
        total,
        skip_reserved,
        intensity_reserved,
        dual_reserved,
        channels,
        lm,
        range,
    )
}

#[allow(clippy::too_many_arguments)]
fn interp_bits_to_pulses(
    start: usize,
    end: usize,
    skip_start: usize,
    bits1: &[i32; BANDS],
    bits2: &[i32; BANDS],
    thresh: &[i32; BANDS],
    caps: &[i32; BANDS],
    total: i32,
    skip_reserved: i32,
    intensity_reserved: i32,
    dual_reserved: i32,
    channels: usize,
    lm: usize,
    range: &mut OpusRangeDecoder,
) -> Allocation {
    let c = channels as i32;
    let mut total = total;
    let mut intensity_reserved = intensity_reserved;
    let mut dual_reserved = dual_reserved;
    let alloc_floor = c << BITRES;
    let stereo = i32::from(channels > 1);
    let log_m = (lm as i32) << BITRES;
    let mut low = 0;
    let mut high = 1 << ALLOC_STEPS;
    for _ in 0..ALLOC_STEPS {
        let middle = (low + high) >> 1;
        let mut sum = 0;
        let mut done = false;
        for j in (start..end).rev() {
            let tmp = bits1[j] + (middle * bits2[j] >> ALLOC_STEPS);
            if tmp >= thresh[j] || done {
                done = true;
                sum += tmp.min(caps[j]);
            } else if tmp >= alloc_floor {
                sum += alloc_floor;
            }
        }
        if sum > total {
            high = middle;
        } else {
            low = middle;
        }
    }
    let mut bits = [0i32; BANDS];
    let mut sum = 0;
    let mut done = false;
    for j in (start..end).rev() {
        let mut tmp = bits1[j] + (low * bits2[j] >> ALLOC_STEPS);
        if tmp < thresh[j] && !done {
            tmp = if tmp >= alloc_floor { alloc_floor } else { 0 };
        } else {
            done = true;
        }
        tmp = tmp.min(caps[j]);
        bits[j] = tmp;
        sum += tmp;
    }
    let band_start = i32::from(EBANDS[start]);
    let mut coded_bands = end;
    loop {
        let j = coded_bands - 1;
        if j <= skip_start {
            total += skip_reserved;
            break;
        }
        let span = i32::from(EBANDS[coded_bands]) - band_start;
        let mut left = total - sum;
        let per_coefficient = left / span;
        left -= span * per_coefficient;
        let remainder = (left - (i32::from(EBANDS[j]) - band_start)).max(0);
        let width = i32::from(EBANDS[coded_bands] - EBANDS[j]);
        let mut band_bits = bits[j] + per_coefficient * width + remainder;
        if band_bits >= thresh[j].max(alloc_floor + (1 << BITRES)) {
            if range.decode_bit_logp(1) {
                break;
            }
            sum += 1 << BITRES;
            band_bits -= 1 << BITRES;
        }
        sum -= bits[j] + intensity_reserved;
        if intensity_reserved > 0 {
            intensity_reserved = i32::from(LOG2_FRAC_TABLE[j - start]);
        }
        sum += intensity_reserved;
        if band_bits >= alloc_floor {
            sum += alloc_floor;
            bits[j] = alloc_floor;
        } else {
            bits[j] = 0;
        }
        coded_bands -= 1;
    }
    let mut intensity = 0;
    if intensity_reserved > 0 {
        intensity = start + range.decode_uint((coded_bands + 1 - start) as u32) as usize;
    }
    if intensity <= start {
        total += dual_reserved;
        dual_reserved = 0;
    }
    let dual_stereo = dual_reserved > 0 && range.decode_bit_logp(1);

    let span = i32::from(EBANDS[coded_bands]) - band_start;
    let mut left = total - sum;
    let per_coefficient = left / span;
    left -= span * per_coefficient;
    for j in start..coded_bands {
        bits[j] += per_coefficient * band_width(j);
    }
    for j in start..coded_bands {
        let tmp = left.min(band_width(j));
        bits[j] += tmp;
        left -= tmp;
    }

    let mut fine_bits = [0i32; BANDS];
    let mut fine_priority = [0i32; BANDS];
    let mut balance = 0;
    let mut j = start;
    while j < coded_bands {
        let n0 = band_width(j);
        let n = n0 << lm;
        bits[j] += balance;
        let excess;
        if n > 1 {
            excess = (bits[j] - caps[j]).max(0);
            bits[j] -= excess;
            let den = c * n + i32::from(channels == 2 && n > 2 && !dual_stereo && j < intensity);
            let nclogn = den * (i32::from(LOG_N[j]) + log_m);
            let mut offset = (nclogn >> 1) - den * FINE_OFFSET;
            if n == 2 {
                offset += den << BITRES >> 2;
            }
            if bits[j] + offset < den * 2 << BITRES {
                offset += nclogn >> 2;
            } else if bits[j] + offset < den * 3 << BITRES {
                offset += nclogn >> 3;
            }
            fine_bits[j] = ((bits[j] + offset + (den << (BITRES - 1))) / (den << BITRES)).max(0);
            if c * fine_bits[j] > bits[j] >> BITRES {
                fine_bits[j] = bits[j] >> stereo >> BITRES;
            }
            fine_bits[j] = fine_bits[j].min(MAX_FINE_BITS);
            fine_priority[j] = i32::from(fine_bits[j] * (den << BITRES) >= bits[j] + offset);
            bits[j] -= c * fine_bits[j] << BITRES;
        } else {
            excess = (bits[j] - (c << BITRES)).max(0);
            bits[j] -= excess;
            fine_bits[j] = 0;
            fine_priority[j] = 1;
        }
        let mut excess = excess;
        if excess > 0 {
            let extra_fine = (excess >> (stereo + BITRES as i32)).min(MAX_FINE_BITS - fine_bits[j]);
            fine_bits[j] += extra_fine;
            let extra_bits = extra_fine * c << BITRES;
            fine_priority[j] = i32::from(extra_bits >= excess - balance);
            excess -= extra_bits;
        }
        balance = excess;
        j += 1;
    }
    while j < end {
        fine_bits[j] = bits[j] >> stereo >> BITRES;
        bits[j] = 0;
        fine_priority[j] = i32::from(fine_bits[j] < 1);
        j += 1;
    }
    Allocation { pulses: bits, fine_bits, fine_priority, intensity, dual_stereo, balance, coded_bands }
}
