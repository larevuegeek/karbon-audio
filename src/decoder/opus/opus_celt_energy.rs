//! Énergies des bandes CELT (RFC 6716, section 4.3.2) : énergie grossière prédite (loi de
//! Laplace), raffinements fins et bits restants. Énergies en log2 (unités de 6 dB).

use super::opus_celt_rate::{BANDS, MAX_FINE_BITS};
use super::opus_celt_tables::{E_PROB_MODEL, SMALL_ENERGY_ICDF};
use super::opus_range_decoder::OpusRangeDecoder;

const LAPLACE_MINP: u32 = 1;
const LAPLACE_NMIN: u32 = 16;
const PRED_COEF: [f32; 4] = [29440.0 / 32768.0, 26112.0 / 32768.0, 21248.0 / 32768.0, 16384.0 / 32768.0];
const BETA_COEF: [f32; 4] = [30147.0 / 32768.0, 22282.0 / 32768.0, 12124.0 / 32768.0, 6554.0 / 32768.0];
const BETA_INTRA: f32 = 4915.0 / 32768.0;

/// Valeur entière signée selon une loi de Laplace (probabilité de 0 : `fs`/32768).
fn laplace_decode(range: &mut OpusRangeDecoder, fs: u32, decay: u32) -> i32 {
    let mut value = 0i32;
    let fm = range.decode_bin(15);
    let mut fl = 0u32;
    let mut fs = fs;
    if fm >= fs {
        value += 1;
        fl = fs;
        fs = ((32768 - LAPLACE_MINP * (2 * LAPLACE_NMIN) - fs) * (16384 - decay) >> 15) + LAPLACE_MINP;
        while fs > LAPLACE_MINP && fm >= fl + 2 * fs {
            fs *= 2;
            fl += fs;
            fs = ((fs - 2 * LAPLACE_MINP) * decay >> 15) + LAPLACE_MINP;
            value += 1;
        }
        if fs <= LAPLACE_MINP {
            let di = (fm - fl) >> 1;
            value += di as i32;
            fl += 2 * di * LAPLACE_MINP;
        }
        if fm < fl + fs {
            value = -value;
        } else {
            fl += fs;
        }
    }
    // Flux invalide : l'intervalle est borné pour rester dans la plage du décodeur.
    let fl = fl.min(32767);
    range.update(fl, (fl + fs).min(32768), 32768);
    value
}

/// Énergie grossière : `energies` = [canal][bande] (2 × 21), mise à jour sur place.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_coarse_energy(
    energies: &mut [f32; 2 * BANDS],
    start: usize,
    end: usize,
    intra: bool,
    range: &mut OpusRangeDecoder,
    channels: usize,
    lm: usize,
) {
    let model = &E_PROB_MODEL[(lm * 2 + usize::from(intra)) * 42..][..42];
    let mut previous = [0f32; 2];
    let (coef, beta) = if intra { (0.0, BETA_INTRA) } else { (PRED_COEF[lm], BETA_COEF[lm]) };
    let budget = range.storage() as i32 * 8;
    for band in start..end {
        for channel in 0..channels {
            let tell = range.tell();
            let qi = if budget - tell >= 15 {
                let pi = 2 * band.min(20);
                laplace_decode(range, u32::from(model[pi]) << 7, u32::from(model[pi + 1]) << 6)
            } else if budget - tell >= 2 {
                let qi = range.decode_icdf(&SMALL_ENERGY_ICDF, 2) as i32;
                (qi >> 1) ^ -(qi & 1)
            } else if budget - tell >= 1 {
                -i32::from(range.decode_bit_logp(1))
            } else {
                -1
            };
            let q = qi as f32;
            let energy = &mut energies[band + channel * BANDS];
            *energy = energy.max(-9.0);
            let tmp = coef * *energy + previous[channel] + q;
            *energy = tmp;
            previous[channel] = previous[channel] + q - beta * q;
        }
    }
}

pub(crate) fn decode_fine_energy(
    energies: &mut [f32; 2 * BANDS],
    start: usize,
    end: usize,
    fine_bits: &[i32; BANDS],
    range: &mut OpusRangeDecoder,
    channels: usize,
) {
    for band in start..end {
        let bits = fine_bits[band];
        if bits <= 0 {
            continue;
        }
        for channel in 0..channels {
            let q2 = range.decode_bits(bits as u32);
            let offset = (q2 as f32 + 0.5) * (1 << (14 - bits)) as f32 * (1.0 / 16384.0) - 0.5;
            energies[band + channel * BANDS] += offset;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_energy_finalise(
    energies: &mut [f32; 2 * BANDS],
    start: usize,
    end: usize,
    fine_bits: &[i32; BANDS],
    fine_priority: &[i32; BANDS],
    bits_left: i32,
    range: &mut OpusRangeDecoder,
    channels: usize,
) {
    let mut bits_left = bits_left;
    for priority in 0..2 {
        let mut band = start;
        while band < end && bits_left >= channels as i32 {
            if fine_bits[band] >= MAX_FINE_BITS || fine_priority[band] != priority {
                band += 1;
                continue;
            }
            for channel in 0..channels {
                let q2 = range.decode_bits(1);
                let offset = (q2 as f32 - 0.5) * (1 << (14 - fine_bits[band] - 1)) as f32 * (1.0 / 16384.0);
                energies[band + channel * BANDS] += offset;
                bits_left -= 1;
            }
            band += 1;
        }
    }
}
