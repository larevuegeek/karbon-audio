//! Décodage des bandes CELT (RFC 6716, section 4.3.4) : partage récursif des bandes (angle
//! entre moitiés ou canaux), repliement spectral, changements de résolution temps-fréquence,
//! stéréo par intensité ou double, anti-effondrement et dénormalisation.
//! Les correctifs de repliement en mode hybride de la RFC 8251 (section 9) sont appliqués.

use super::opus_celt_pvq::{MAX_BAND_SIZE, PvqScratch, SPREAD_AGGRESSIVE, decode_vector, lcg_rand, renormalise};
use super::opus_celt_rate::{
    BANDS, QTHETA_OFFSET, QTHETA_OFFSET_TWOPHASE, bits_to_pulses, get_pulses, pulse_cache, pulses_to_bits,
};
use super::opus_celt_tables::{E_MEANS, EBANDS, LOG_N};
use super::opus_range_decoder::{BITRES, OpusRangeDecoder, ilog};

/// Coefficients codés au plus par canal (bande 21 × 8 en 20 ms).
pub(crate) const MAX_CODED: usize = 800;

const ORDERY_TABLE: [usize; 30] =
    [1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5];
const BIT_INTERLEAVE_TABLE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
const BIT_DEINTERLEAVE_TABLE: [u32; 16] =
    [0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF];
/// Constantes de la référence (`.70710678f`, `1.41421356f`), gardées telles quelles.
#[allow(clippy::approx_constant)]
const SQRT_2: f32 = 1.414_213_56;
#[allow(clippy::approx_constant)]
const SQRT_HALF: f32 = 0.707_106_78;

/// `exp2` de la référence flottante : `exp(ln 2 · x)` en double précision.
#[inline(always)]
pub(crate) fn celt_exp2(x: f32) -> f32 {
    (std::f64::consts::LN_2 * f64::from(x)).exp() as f32
}

#[inline(always)]
fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + i32::from(a as i16) * i32::from(b as i16)) >> 15
}

fn bitexact_cos(x: i32) -> i32 {
    let tmp = (4096 + x * x) >> 13;
    let x2 = i32::from(tmp as i16);
    let x2 = (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)));
    1 + i32::from(x2 as i16)
}

fn bitexact_log2tan(sin: i32, cos: i32) -> i32 {
    let lc = ilog(cos as u32) as i32;
    let ls = ilog(sin as u32) as i32;
    let cos = cos << (15 - lc);
    let sin = sin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(sin, frac_mul16(sin, -2597) + 7932)
        - frac_mul16(cos, frac_mul16(cos, -2597) + 7932)
}

fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2_TABLE8: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b - pulse_cap - (4 << BITRES)).min((b + n2 * offset) / n2);
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 7) as usize] >> (14 - (qb >> BITRES));
        (qn + 1) >> 1 << 1
    }
}

fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let half = n0 >> 1;
    for i in 0..stride {
        for j in 0..half {
            let a = stride * 2 * j + i;
            let b = stride * (2 * j + 1) + i;
            let tmp1 = SQRT_HALF * x[a];
            let tmp2 = SQRT_HALF * x[b];
            x[a] = tmp1 + tmp2;
            x[b] = tmp1 - tmp2;
        }
    }
}

fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0f32; MAX_BAND_SIZE];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[ordery[i] * n0 + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0f32; MAX_BAND_SIZE];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[ordery[i] * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32) {
    let mut xp = 0f32;
    let mut side = 0f32;
    for (&a, &b) in x.iter().zip(y.iter()) {
        xp += b * a;
        side += b * b;
    }
    let xp = mid * xp;
    let el = mid * mid + side - 2.0 * xp;
    let er = mid * mid + side + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let lgain = 1.0 / el.sqrt();
    let rgain = 1.0 / er.sqrt();
    for (a, b) in x.iter_mut().zip(y.iter_mut()) {
        let l = mid * *a;
        let r = *b;
        *a = lgain * (l - r);
        *b = rgain * (l + r);
    }
}

/// État partagé du décodage d'une bande.
struct BandContext<'a, 'b> {
    range: &'a mut OpusRangeDecoder<'b>,
    pvq: &'a mut PvqScratch,
    band: usize,
    intensity: usize,
    spread: usize,
    tf_change: i32,
    remaining_bits: i32,
    seed: u32,
    disable_inverse: bool,
}

impl BandContext<'_, '_> {
    /// Signe d'une bande d'un seul coefficient, s'il reste au moins un bit.
    fn decode_sign(&mut self, b: &mut i32) -> f32 {
        let mut sign = 0;
        if self.remaining_bits >= 1 << BITRES {
            sign = self.range.decode_bits(1);
            self.remaining_bits -= 1 << BITRES;
            *b -= 1 << BITRES;
        }
        if sign != 0 { -1.0 } else { 1.0 }
    }

    /// `quant_band` en décodage. `lowband` est une copie privée de la bande de repliement.
    #[allow(clippy::too_many_arguments)]
    fn decode_band(
        &mut self,
        x: &mut [f32],
        mut y: Option<&mut [f32]>,
        mut b: i32,
        blocks: usize,
        mut lowband: Option<&mut [f32]>,
        mut lm: i32,
        mut lowband_out: Option<&mut [f32]>,
        level: u32,
        gain: f32,
        mut fill: u32,
    ) -> u32 {
        let n0 = x.len();
        let mut n = n0;
        let mut blocks_now = blocks;
        let mut n_b = n / blocks.max(1);
        let mut b0 = blocks;
        let long_blocks = b0 == 1;
        let mut n_b0 = n_b;
        let mut time_divide = 0;
        let mut recombine = 0;
        let mut inverse = false;
        let mut cm: u32;
        let stereo = y.is_some();
        let mut split = stereo;
        let mut tf_change = self.tf_change;

        if n == 1 {
            x[0] = self.decode_sign(&mut b);
            if let Some(y) = y.as_deref_mut() {
                y[0] = self.decode_sign(&mut b);
            }
            if let Some(out) = lowband_out {
                out[0] = x[0];
            }
            return 1;
        }

        if !stereo && level == 0 {
            if tf_change > 0 {
                recombine = tf_change as usize;
            }
            for k in 0..recombine {
                if let Some(low) = lowband.as_deref_mut() {
                    haar1(low, n >> k, 1 << k);
                }
                fill =
                    BIT_INTERLEAVE_TABLE[(fill & 0xF) as usize] | BIT_INTERLEAVE_TABLE[(fill >> 4 & 0xF) as usize] << 2;
            }
            blocks_now >>= recombine;
            n_b <<= recombine;
            while n_b & 1 == 0 && tf_change < 0 {
                if let Some(low) = lowband.as_deref_mut() {
                    haar1(low, n_b, blocks_now);
                }
                fill |= fill << blocks_now;
                blocks_now <<= 1;
                n_b >>= 1;
                time_divide += 1;
                tf_change += 1;
            }
            b0 = blocks_now;
            n_b0 = n_b;
            if b0 > 1 {
                if let Some(low) = lowband.as_deref_mut() {
                    deinterleave_hadamard(low, n_b >> recombine, b0 << recombine, long_blocks);
                }
            }
        }

        let cache = pulse_cache(self.band, lm);
        let mut x_half = None;
        if !stereo && lm != -1 && b > i32::from(cache[usize::from(cache[0])]) + 12 && n > 2 {
            n >>= 1;
            split = true;
            lm -= 1;
            if blocks_now == 1 {
                fill = (fill & 1) | (fill << 1);
            }
            blocks_now = (blocks_now + 1) >> 1;
            x_half = Some(n);
        }

        if split {
            let pulse_cap = i32::from(LOG_N[self.band]) + lm * (1 << BITRES);
            let offset = (pulse_cap >> 1) - if stereo && n == 2 { QTHETA_OFFSET_TWOPHASE } else { QTHETA_OFFSET };
            let mut qn = compute_qn(n as i32, b, offset, pulse_cap, stereo);
            if stereo && self.band >= self.intensity {
                qn = 1;
            }
            let tell = self.range.tell_frac() as i32;
            let mut itheta = 0i32;
            if qn != 1 {
                if stereo && n > 2 {
                    let p0 = 3;
                    let x0 = qn / 2;
                    let ft = p0 * (x0 + 1) + x0;
                    let fs = self.range.decode(ft as u32) as i32;
                    let x = if fs < (x0 + 1) * p0 { fs / p0 } else { x0 + 1 + (fs - (x0 + 1) * p0) };
                    let (low, high) = if x <= x0 {
                        (p0 * x, p0 * (x + 1))
                    } else {
                        ((x - 1 - x0) + (x0 + 1) * p0, (x - x0) + (x0 + 1) * p0)
                    };
                    self.range.update(low as u32, high as u32, ft as u32);
                    itheta = x;
                } else if b0 > 1 || stereo {
                    itheta = self.range.decode_uint((qn + 1) as u32) as i32;
                } else {
                    let half = qn >> 1;
                    let ft = (half + 1) * (half + 1);
                    let fm = self.range.decode(ft as u32) as i32;
                    let (fs, fl);
                    if fm < (half * (half + 1) >> 1) {
                        itheta = (((8 * fm as u32 + 1).isqrt() as i32) - 1) >> 1;
                        fs = itheta + 1;
                        fl = itheta * (itheta + 1) >> 1;
                    } else {
                        itheta = (2 * (qn + 1) - ((8 * (ft - fm - 1) as u32 + 1).isqrt() as i32)) >> 1;
                        fs = qn + 1 - itheta;
                        fl = ft - ((qn + 1 - itheta) * (qn + 2 - itheta) >> 1);
                    }
                    self.range.update(fl as u32, (fl + fs) as u32, ft as u32);
                }
                itheta = itheta * 16384 / qn;
            } else if stereo {
                inverse = if b > 2 << BITRES && self.remaining_bits > 2 << BITRES {
                    self.range.decode_bit_logp(2)
                } else {
                    false
                };
                if self.disable_inverse {
                    inverse = false;
                }
                itheta = 0;
            }
            let qalloc = self.range.tell_frac() as i32 - tell;
            b -= qalloc;

            let original_fill = fill;
            let (imid, iside, mut delta);
            if itheta == 0 {
                imid = 32767;
                iside = 0;
                fill &= (1 << blocks_now) - 1;
                delta = -16384;
            } else if itheta == 16384 {
                imid = 0;
                iside = 32767;
                fill &= ((1 << blocks_now) - 1) << blocks_now;
                delta = 16384;
            } else {
                imid = bitexact_cos(itheta);
                iside = bitexact_cos(16384 - itheta);
                delta = frac_mul16(((n as i32) - 1) << 7, bitexact_log2tan(iside, imid));
            }
            let mid = (1.0 / 32768.0) * imid as f32;
            let side = (1.0 / 32768.0) * iside as f32;

            if n == 2 && stereo {
                let y = y.as_deref_mut().unwrap_or(&mut []);
                let mut mbits = b;
                let mut sbits = 0;
                if itheta != 0 && itheta != 16384 {
                    sbits = 1 << BITRES;
                }
                mbits -= sbits;
                let swap = itheta > 8192;
                self.remaining_bits -= qalloc + sbits;
                let mut sign = 0;
                if sbits != 0 {
                    sign = self.range.decode_bits(1) as i32;
                }
                let sign = (1 - 2 * sign) as f32;
                let (x2, y2): (&mut [f32], &mut [f32]) = if swap { (y, &mut *x) } else { (&mut *x, y) };
                cm =
                    self.decode_band(x2, None, mbits, blocks_now, lowband, lm, lowband_out, level, gain, original_fill);
                y2[0] = -sign * x2[1];
                y2[1] = sign * x2[0];
                let (x, y) = if swap { (y2, x2) } else { (x2, y2) };
                x[0] *= mid;
                x[1] *= mid;
                y[0] *= side;
                y[1] *= side;
                let tmp = x[0];
                x[0] = tmp - y[0];
                y[0] = tmp + y[0];
                let tmp = x[1];
                x[1] = tmp - y[1];
                y[1] = tmp + y[1];
                if inverse {
                    y[0] = -y[0];
                    y[1] = -y[1];
                }
                return cm;
            }

            if b0 > 1 && !stereo && itheta & 0x3fff != 0 {
                if itheta > 8192 {
                    delta -= delta >> (4 - lm);
                } else {
                    delta = 0.min(delta + ((n as i32) << BITRES >> (5 - lm)));
                }
            }
            let mut mbits = 0.max(b.min((b - delta) / 2));
            let mut sbits = b - mbits;
            self.remaining_bits -= qalloc;
            let (low_mid, low_side) = match lowband {
                Some(low) if !stereo => {
                    let (a, c) = low.split_at_mut(n);
                    (Some(a), Some(c))
                }
                other => (other, None),
            };
            let (next_out, next_level) = if stereo { (lowband_out.take(), 0) } else { (None, level + 1) };
            let (xm, ys): (&mut [f32], &mut [f32]) = match x_half {
                Some(half) => x.split_at_mut(half),
                None => (&mut *x, y.as_deref_mut().unwrap_or(&mut [])),
            };
            let mid_gain = if stereo { 1.0 } else { gain * mid };
            let shift = if stereo { 0 } else { b0 >> 1 };
            let mut rebalance = self.remaining_bits;
            if mbits >= sbits {
                cm = self.decode_band(xm, None, mbits, blocks_now, low_mid, lm, next_out, next_level, mid_gain, fill);
                rebalance = mbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 0 {
                    sbits += rebalance - (3 << BITRES);
                }
                cm |= self.decode_band(
                    ys,
                    None,
                    sbits,
                    blocks_now,
                    low_side,
                    lm,
                    None,
                    next_level,
                    gain * side,
                    fill >> blocks_now,
                ) << shift;
            } else {
                cm = self.decode_band(
                    ys,
                    None,
                    sbits,
                    blocks_now,
                    low_side,
                    lm,
                    None,
                    next_level,
                    gain * side,
                    fill >> blocks_now,
                ) << shift;
                rebalance = sbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 16384 {
                    mbits += rebalance - (3 << BITRES);
                }
                cm |= self.decode_band(xm, None, mbits, blocks_now, low_mid, lm, next_out, next_level, mid_gain, fill);
            }
            if stereo {
                // Remise en canaux gauche/droit.
                if let Some(y) = y.as_deref_mut() {
                    stereo_merge(x, y, mid);
                    if inverse {
                        for value in y.iter_mut() {
                            *value = -*value;
                        }
                    }
                }
                return cm;
            }
        } else {
            let mut q = bits_to_pulses(self.band, lm, b);
            let mut current = pulses_to_bits(self.band, lm, q);
            self.remaining_bits -= current;
            while self.remaining_bits < 0 && q > 0 {
                self.remaining_bits += current;
                q -= 1;
                current = pulses_to_bits(self.band, lm, q);
                self.remaining_bits -= current;
            }
            if q != 0 {
                let pulses = get_pulses(q) as usize;
                cm = decode_vector(x, pulses, self.spread, blocks_now, gain, self.range, self.pvq);
            } else {
                let mask = ((1u64 << blocks_now) - 1) as u32;
                fill &= mask;
                cm = 0;
                if fill == 0 {
                    x.fill(0.0);
                } else {
                    match lowband.as_deref() {
                        None => {
                            for value in x.iter_mut() {
                                self.seed = lcg_rand(self.seed);
                                *value = ((self.seed as i32) >> 20) as f32;
                            }
                            cm = mask;
                        }
                        Some(low) => {
                            for (value, &l) in x.iter_mut().zip(low.iter()) {
                                self.seed = lcg_rand(self.seed);
                                let tmp = if self.seed & 0x8000 != 0 { 1.0 / 256.0 } else { -1.0 / 256.0 };
                                *value = l + tmp;
                            }
                            cm = fill;
                        }
                    }
                    renormalise(x, gain);
                }
            }
        }

        if level == 0 {
            if b0 > 1 {
                interleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
            }
            let mut n_b = n_b0;
            let mut blocks_now = b0;
            for _ in 0..time_divide {
                blocks_now >>= 1;
                n_b <<= 1;
                cm |= cm >> blocks_now;
                haar1(x, n_b, blocks_now);
            }
            for k in 0..recombine {
                cm = BIT_DEINTERLEAVE_TABLE[(cm & 0xF) as usize];
                haar1(x, n0 >> k, 1 << k);
            }
            blocks_now <<= recombine;
            if let Some(out) = lowband_out {
                let scale = (n0 as f32).sqrt();
                for (o, &value) in out.iter_mut().zip(x.iter()) {
                    *o = scale * value;
                }
            }
            cm &= ((1u64 << blocks_now) - 1) as u32;
        }
        cm
    }
}

/// Tampons de `decode_all_bands`, préalloués.
pub(crate) struct BandScratch {
    norm: Vec<f32>,
    lowband: Vec<f32>,
    pvq: PvqScratch,
}

impl BandScratch {
    pub(crate) fn new() -> Self {
        Self { norm: vec![0.0; 2 * MAX_CODED], lowband: vec![0.0; MAX_BAND_SIZE], pvq: PvqScratch::new() }
    }
}

/// Paramètres de `decode_all_bands`.
pub(crate) struct BandsParams<'a> {
    pub start: usize,
    pub end: usize,
    pub pulses: &'a [i32; BANDS],
    pub short_blocks: bool,
    pub spread: usize,
    pub dual_stereo: bool,
    pub intensity: usize,
    pub tf_res: &'a [i32; BANDS],
    pub total_bits: i32,
    pub balance: i32,
    pub lm: usize,
    pub coded_bands: usize,
    pub disable_inverse: bool,
}

/// `quant_all_bands` en décodage : `x` et `y` reçoivent les spectres normalisés.
pub(crate) fn decode_all_bands(
    params: &BandsParams,
    x: &mut [f32],
    mut y: Option<&mut [f32]>,
    collapse_masks: &mut [u8; 2 * BANDS],
    range: &mut OpusRangeDecoder,
    seed: &mut u32,
    scratch: &mut BandScratch,
) {
    let channels = if y.is_some() { 2 } else { 1 };
    let m = 1usize << params.lm;
    let blocks = if params.short_blocks { m } else { 1 };
    let (norm, norm2) = scratch.norm.split_at_mut(MAX_CODED);
    let lowband_buf = &mut scratch.lowband;
    let mut context = BandContext {
        range,
        pvq: &mut scratch.pvq,
        band: 0,
        intensity: params.intensity,
        spread: params.spread,
        tf_change: 0,
        remaining_bits: 0,
        seed: *seed,
        disable_inverse: params.disable_inverse,
    };
    let start = params.start;
    let mut balance = params.balance;
    let mut dual_stereo = params.dual_stereo;
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    let band_pos = |band: usize| m * EBANDS[band] as usize;

    for i in start..params.end {
        let n = band_pos(i + 1) - band_pos(i);
        let tell = context.range.tell_frac() as i32;
        if i != start {
            balance -= tell;
        }
        context.remaining_bits = params.total_bits - tell - 1;
        let b = if i < params.coded_bands {
            let current = balance / 3.min(params.coded_bands as i32 - i as i32);
            0.max(16383.min((context.remaining_bits + 1).min(params.pulses[i] + current)))
        } else {
            0
        };
        if (band_pos(i) as i64 - n as i64 >= band_pos(start) as i64 || i == start + 1)
            && (update_lowband || lowband_offset == 0)
        {
            lowband_offset = i;
        }
        if i == start + 1 && start + 2 <= BANDS {
            // RFC 8251 : la première bande est prolongée pour pouvoir replier la deuxième.
            let n1 = m * (EBANDS[start + 1] - EBANDS[start]) as usize;
            let n2 = m * (EBANDS[start + 2] - EBANDS[start + 1]) as usize;
            let offset = band_pos(start);
            if n2 > n1 {
                norm.copy_within(offset + 2 * n1 - n2..offset + n1, offset + n1);
                if channels == 2 {
                    norm2.copy_within(offset + 2 * n1 - n2..offset + n1, offset + n1);
                }
            }
        }
        context.band = i;
        context.tf_change = params.tf_res[i];

        let mut effective_lowband = None;
        let (mut x_cm, mut y_cm);
        if lowband_offset != 0 && (params.spread != SPREAD_AGGRESSIVE || blocks > 1 || params.tf_res[i] < 0) {
            let effective = band_pos(start).max(band_pos(lowband_offset).saturating_sub(n));
            effective_lowband = Some(effective);
            let mut fold_start = lowband_offset;
            loop {
                fold_start -= 1;
                if band_pos(fold_start) <= effective || fold_start == 0 {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if !(fold_end < i && band_pos(fold_end) < effective + n) {
                    break;
                }
            }
            x_cm = 0;
            y_cm = 0;
            let mut fold = fold_start;
            loop {
                x_cm |= u32::from(collapse_masks[fold * channels]);
                y_cm |= u32::from(collapse_masks[fold * channels + channels - 1]);
                fold += 1;
                if fold >= fold_end {
                    break;
                }
            }
        } else {
            x_cm = (1u32 << blocks) - 1;
            y_cm = x_cm;
        }

        if dual_stereo && i == params.intensity {
            dual_stereo = false;
            for j in band_pos(start)..band_pos(i) {
                norm[j] = 0.5 * (norm[j] + norm2[j]);
            }
        }
        let range = band_pos(i)..band_pos(i + 1);
        let out_range = band_pos(i)..band_pos(i) + n;
        if dual_stereo {
            let y = y.as_deref_mut().unwrap_or(&mut []);
            let lowband = effective_lowband.map(|start| {
                lowband_buf[..n].copy_from_slice(&norm[start..start + n]);
                &mut lowband_buf[..n]
            });
            x_cm = context.decode_band(
                &mut x[range.clone()],
                None,
                b / 2,
                blocks,
                lowband,
                params.lm as i32,
                Some(&mut norm[out_range.clone()]),
                0,
                1.0,
                x_cm,
            );
            let lowband = effective_lowband.map(|start| {
                lowband_buf[..n].copy_from_slice(&norm2[start..start + n]);
                &mut lowband_buf[..n]
            });
            y_cm = context.decode_band(
                &mut y[range],
                None,
                b / 2,
                blocks,
                lowband,
                params.lm as i32,
                Some(&mut norm2[out_range]),
                0,
                1.0,
                y_cm,
            );
        } else {
            let lowband = effective_lowband.map(|start| {
                lowband_buf[..n].copy_from_slice(&norm[start..start + n]);
                &mut lowband_buf[..n]
            });
            let y_band = y.as_deref_mut().map(|y| &mut y[range.clone()]);
            x_cm = context.decode_band(
                &mut x[range],
                y_band,
                b,
                blocks,
                lowband,
                params.lm as i32,
                Some(&mut norm[out_range]),
                0,
                1.0,
                x_cm | y_cm,
            );
            y_cm = x_cm;
        }
        collapse_masks[i * channels] = x_cm as u8;
        collapse_masks[i * channels + channels - 1] = y_cm as u8;
        balance += params.pulses[i] + tell;
        update_lowband = b > (n as i32) << BITRES;
    }
    *seed = context.seed;
}

/// Anti-effondrement : bruit dans les blocs courts restés vides.
#[allow(clippy::too_many_arguments)]
pub(crate) fn anti_collapse(
    x: &mut [f32],
    frame: usize,
    collapse_masks: &[u8; 2 * BANDS],
    lm: usize,
    channels: usize,
    start: usize,
    end: usize,
    log_e: &[f32; 2 * BANDS],
    prev1: &[f32; 2 * BANDS],
    prev2: &[f32; 2 * BANDS],
    pulses: &[i32; BANDS],
    seed: u32,
) {
    let mut seed = seed;
    for i in start..end {
        let n0 = (EBANDS[i + 1] - EBANDS[i]) as usize;
        let depth = (1 + pulses[i]) / ((n0 as i32) << lm);
        let thresh = 0.5 * celt_exp2(-0.125 * depth as f32);
        let sqrt_1 = 1.0 / (((n0 << lm) as f64).sqrt() as f32);
        for c in 0..channels {
            let mut p1 = prev1[c * BANDS + i];
            let mut p2 = prev2[c * BANDS + i];
            if channels == 1 {
                p1 = p1.max(prev1[BANDS + i]);
                p2 = p2.max(prev2[BANDS + i]);
            }
            let ediff = (log_e[c * BANDS + i] - p1.min(p2)).max(0.0);
            let mut r = 2.0 * celt_exp2(-ediff);
            if lm == 3 {
                r *= SQRT_2;
            }
            let r = r.min(thresh) * sqrt_1;
            let base = c * frame + ((EBANDS[i] as usize) << lm);
            let band = &mut x[base..base + (n0 << lm)];
            let mut renormalize = false;
            for k in 0..1usize << lm {
                if collapse_masks[i * channels + c] & (1 << k) == 0 {
                    for j in 0..n0 {
                        seed = lcg_rand(seed);
                        band[(j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                renormalise(band, 1.0);
            }
        }
    }
}

/// Dénormalisation d'un canal : `freq` = `x` × amplitude de la bande ; zéros au-delà.
pub(crate) fn denormalise_bands(
    x: &[f32],
    freq: &mut [f32],
    energies: &[f32],
    start: usize,
    end: usize,
    m: usize,
    silence: bool,
) {
    let (start, end) = if silence { (0, 0) } else { (start, end) };
    let first = m * EBANDS[start] as usize;
    freq[..first].fill(0.0);
    for band in start..end {
        let lg = (energies[band] + E_MEANS[band]).min(32.0);
        let gain = celt_exp2(lg);
        let range = m * EBANDS[band] as usize..m * EBANDS[band + 1] as usize;
        for (f, &value) in freq[range.clone()].iter_mut().zip(&x[range]) {
            *f = value * gain;
        }
    }
    let last = m * EBANDS[end] as usize;
    freq[last..].fill(0.0);
}

#[cfg(test)]
#[path = "opus_celt_bands_tests.rs"]
mod tests;
