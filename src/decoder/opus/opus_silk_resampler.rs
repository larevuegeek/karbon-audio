//! Rééchantillonneur de SILK (resampler.c et resampler_private_*.c) : conversion de la
//! fréquence interne (8, 12 ou 16 kHz) vers la fréquence de sortie (8 à 48 kHz).

use super::opus_silk_math::{rshift_round, sat16, smlabb, smlawb, smulbb, smulwb, smulww};
use super::opus_silk_tables::{
    SILK_RESAMPLER_1_2_COEFS, SILK_RESAMPLER_1_3_COEFS, SILK_RESAMPLER_1_4_COEFS, SILK_RESAMPLER_1_6_COEFS,
    SILK_RESAMPLER_2_3_COEFS, SILK_RESAMPLER_3_4_COEFS, SILK_RESAMPLER_FRAC_FIR_12, SILK_RESAMPLER_UP2_HQ_0,
    SILK_RESAMPLER_UP2_HQ_1,
};

const MAX_IIR_ORDER: usize = 6;
const MAX_FIR_ORDER: usize = 36;
const ORDER_FIR_12: usize = 8;
const DOWN_ORDER_FIR0: usize = 18;
const DOWN_ORDER_FIR1: usize = 24;
const DOWN_ORDER_FIR2: usize = 36;
const MAX_BATCH_SIZE_MS: usize = 10;
const MAX_BATCH_SIZE_IN: usize = MAX_BATCH_SIZE_MS * 48;

/// Retards de compensation du décodeur (entrée 8/12/16 kHz × sortie 8/12/16/24/48 kHz).
const DELAY_MATRIX_DEC: [[u8; 5]; 3] = [[4, 0, 2, 0, 0], [0, 9, 4, 7, 4], [0, 3, 12, 7, 7]];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResamplerKind {
    Copy,
    Up2Hq,
    IirFir,
    DownFir,
}

/// État du rééchantillonneur (`silk_resampler_state_struct`).
#[derive(Clone, Copy)]
pub(crate) struct SilkResampler {
    s_iir: [i32; MAX_IIR_ORDER],
    /// Mémoire RIF de `IIR_FIR` (16 bits).
    s_fir16: [i16; ORDER_FIR_12],
    /// Mémoire RIF de `down_FIR` (32 bits).
    s_fir32: [i32; MAX_FIR_ORDER],
    delay_buf: [i16; 48],
    kind: ResamplerKind,
    batch_size: usize,
    inv_ratio_q16: i32,
    fir_order: usize,
    fir_fracs: i32,
    fs_in_khz: usize,
    fs_out_khz: usize,
    input_delay: usize,
    coefs: &'static [i16],
}

/// `rateID` : 8000, 12000, 16000, 24000, 48000 → 0..4.
fn rate_id(rate: i32) -> usize {
    ((((rate >> 12) - i32::from(rate > 16000)) >> i32::from(rate > 24000)) - 1).clamp(0, 4) as usize
}

impl SilkResampler {
    pub(crate) fn new() -> Self {
        Self {
            s_iir: [0; MAX_IIR_ORDER],
            s_fir16: [0; ORDER_FIR_12],
            s_fir32: [0; MAX_FIR_ORDER],
            delay_buf: [0; 48],
            kind: ResamplerKind::Copy,
            batch_size: 0,
            inv_ratio_q16: 0,
            fir_order: 0,
            fir_fracs: 0,
            fs_in_khz: 0,
            fs_out_khz: 0,
            input_delay: 0,
            coefs: &[],
        }
    }

    /// Remise à zéro complète (`silk_memset` de la structure).
    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }

    /// `silk_resampler_init` (décodeur) ; faux si le couple de fréquences n'est pas géré.
    pub(crate) fn init(&mut self, fs_hz_in: i32, fs_hz_out: i32) -> bool {
        self.clear();
        if !matches!(fs_hz_in, 8000 | 12000 | 16000) || !matches!(fs_hz_out, 8000 | 12000 | 16000 | 24000 | 48000) {
            return false;
        }
        self.input_delay = usize::from(DELAY_MATRIX_DEC[rate_id(fs_hz_in)][rate_id(fs_hz_out)]);
        self.fs_in_khz = (fs_hz_in / 1000) as usize;
        self.fs_out_khz = (fs_hz_out / 1000) as usize;
        self.batch_size = self.fs_in_khz * MAX_BATCH_SIZE_MS;
        let mut up2x = 0;
        if fs_hz_out > fs_hz_in {
            if fs_hz_out == 2 * fs_hz_in {
                self.kind = ResamplerKind::Up2Hq;
            } else {
                self.kind = ResamplerKind::IirFir;
                up2x = 1;
            }
        } else if fs_hz_out < fs_hz_in {
            self.kind = ResamplerKind::DownFir;
            let (fracs, order, coefs): (i32, usize, &'static [i16]) = if fs_hz_out * 4 == fs_hz_in * 3 {
                (3, DOWN_ORDER_FIR0, &SILK_RESAMPLER_3_4_COEFS)
            } else if fs_hz_out * 3 == fs_hz_in * 2 {
                (2, DOWN_ORDER_FIR0, &SILK_RESAMPLER_2_3_COEFS)
            } else if fs_hz_out * 2 == fs_hz_in {
                (1, DOWN_ORDER_FIR1, &SILK_RESAMPLER_1_2_COEFS)
            } else if fs_hz_out * 3 == fs_hz_in {
                (1, DOWN_ORDER_FIR2, &SILK_RESAMPLER_1_3_COEFS)
            } else if fs_hz_out * 4 == fs_hz_in {
                (1, DOWN_ORDER_FIR2, &SILK_RESAMPLER_1_4_COEFS)
            } else if fs_hz_out * 6 == fs_hz_in {
                (1, DOWN_ORDER_FIR2, &SILK_RESAMPLER_1_6_COEFS)
            } else {
                self.clear();
                return false;
            };
            self.fir_fracs = fracs;
            self.fir_order = order;
            self.coefs = coefs;
        } else {
            self.kind = ResamplerKind::Copy;
        }
        self.inv_ratio_q16 = ((fs_hz_in << (14 + up2x)) / fs_hz_out) << 2;
        while smulww(self.inv_ratio_q16, fs_hz_out) < (fs_hz_in << up2x) {
            self.inv_ratio_q16 += 1;
        }
        true
    }

    /// `silk_resampler` : `input` (au moins 1 ms) vers `out` ; rend le nombre d'échantillons
    /// produits. `out` doit contenir `input.len() × fs_out / fs_in` échantillons.
    pub(crate) fn process(&mut self, out: &mut [i16], input: &[i16]) -> usize {
        let fs_in = self.fs_in_khz;
        let fs_out = self.fs_out_khz;
        let in_len = input.len();
        if fs_in == 0 || in_len < fs_in || self.input_delay > fs_in || out.len() < in_len * fs_out / fs_in {
            return 0;
        }
        let n_samples = fs_in - self.input_delay;
        self.delay_buf[self.input_delay..fs_in].copy_from_slice(&input[..n_samples]);
        let delay = self.delay_buf;
        let rest = &input[n_samples..n_samples + in_len - fs_in];
        let written = match self.kind {
            ResamplerKind::Up2Hq => {
                up2_hq(&mut self.s_iir, &mut out[..2 * fs_in], &delay[..fs_in]);
                up2_hq(&mut self.s_iir, &mut out[fs_out..fs_out + 2 * rest.len()], rest);
                fs_out + 2 * rest.len()
            }
            ResamplerKind::IirFir => {
                self.iir_fir(out, &delay[..fs_in]);
                fs_out + self.iir_fir(&mut out[fs_out..], rest)
            }
            ResamplerKind::DownFir => {
                self.down_fir(out, &delay[..fs_in]);
                fs_out + self.down_fir(&mut out[fs_out..], rest)
            }
            ResamplerKind::Copy => {
                out[..fs_in].copy_from_slice(&delay[..fs_in]);
                out[fs_out..fs_out + rest.len()].copy_from_slice(rest);
                fs_out + rest.len()
            }
        };
        self.delay_buf[..self.input_delay].copy_from_slice(&input[in_len - self.input_delay..]);
        written
    }

    /// `silk_resampler_private_IIR_FIR` : suréchantillonnage 2x puis interpolation RIF.
    fn iir_fir(&mut self, out: &mut [i16], mut input: &[i16]) -> usize {
        let mut buf = [0i16; 2 * MAX_BATCH_SIZE_IN + ORDER_FIR_12];
        buf[..ORDER_FIR_12].copy_from_slice(&self.s_fir16);
        let increment = self.inv_ratio_q16.max(1);
        let mut written = 0;
        let mut n_samples_in;
        loop {
            n_samples_in = input.len().min(self.batch_size);
            up2_hq(&mut self.s_iir, &mut buf[ORDER_FIR_12..ORDER_FIR_12 + 2 * n_samples_in], &input[..n_samples_in]);
            let max_index_q16 = (n_samples_in as i32) << (16 + 1);
            let mut index_q16 = 0;
            while index_q16 < max_index_q16 {
                let table_index = smulwb(index_q16 & 0xffff, 12) as usize;
                let b = &buf[(index_q16 >> 16) as usize..(index_q16 >> 16) as usize + ORDER_FIR_12];
                let fir = &SILK_RESAMPLER_FRAC_FIR_12[table_index];
                let rev = &SILK_RESAMPLER_FRAC_FIR_12[11 - table_index];
                let mut res_q15 = smulbb(i32::from(b[0]), i32::from(fir[0]));
                res_q15 = smlabb(res_q15, i32::from(b[1]), i32::from(fir[1]));
                res_q15 = smlabb(res_q15, i32::from(b[2]), i32::from(fir[2]));
                res_q15 = smlabb(res_q15, i32::from(b[3]), i32::from(fir[3]));
                res_q15 = smlabb(res_q15, i32::from(b[4]), i32::from(rev[3]));
                res_q15 = smlabb(res_q15, i32::from(b[5]), i32::from(rev[2]));
                res_q15 = smlabb(res_q15, i32::from(b[6]), i32::from(rev[1]));
                res_q15 = smlabb(res_q15, i32::from(b[7]), i32::from(rev[0]));
                if let Some(slot) = out.get_mut(written) {
                    *slot = sat16(rshift_round(res_q15, 15));
                }
                written += 1;
                index_q16 += increment;
            }
            input = &input[n_samples_in..];
            if !input.is_empty() {
                buf.copy_within(2 * n_samples_in..2 * n_samples_in + ORDER_FIR_12, 0);
            } else {
                break;
            }
        }
        self.s_fir16.copy_from_slice(&buf[2 * n_samples_in..2 * n_samples_in + ORDER_FIR_12]);
        written
    }

    /// `silk_resampler_private_down_FIR` : filtre AR2 puis interpolation RIF.
    fn down_fir(&mut self, out: &mut [i16], mut input: &[i16]) -> usize {
        let order = self.fir_order;
        let mut buf = [0i32; MAX_BATCH_SIZE_IN + MAX_FIR_ORDER];
        buf[..order].copy_from_slice(&self.s_fir32[..order]);
        let coefs = self.coefs;
        let fir = &coefs[2..];
        let fracs = self.fir_fracs;
        let increment = self.inv_ratio_q16.max(1);
        let mut written = 0;
        let mut n_samples_in;
        loop {
            n_samples_in = input.len().min(self.batch_size);
            ar2(&mut self.s_iir, &mut buf[order..order + n_samples_in], &input[..n_samples_in], coefs);
            let max_index_q16 = (n_samples_in as i32) << 16;
            let mut index_q16 = 0;
            while index_q16 < max_index_q16 {
                let b = &buf[(index_q16 >> 16) as usize..(index_q16 >> 16) as usize + order];
                let res_q6 = match order {
                    DOWN_ORDER_FIR0 => {
                        let ind = smulwb(index_q16 & 0xffff, fracs) as usize;
                        let ip = &fir[DOWN_ORDER_FIR0 / 2 * ind..];
                        let mut res = smulwb(b[0], i32::from(ip[0]));
                        for j in 1..9 {
                            res = smlawb(res, b[j], i32::from(ip[j]));
                        }
                        let ip = &fir[DOWN_ORDER_FIR0 / 2 * (fracs as usize - 1 - ind)..];
                        for j in 0..9 {
                            res = smlawb(res, b[17 - j], i32::from(ip[j]));
                        }
                        res
                    }
                    _ => {
                        let mut res = smulwb(b[0].wrapping_add(b[order - 1]), i32::from(fir[0]));
                        for j in 1..order / 2 {
                            res = smlawb(res, b[j].wrapping_add(b[order - 1 - j]), i32::from(fir[j]));
                        }
                        res
                    }
                };
                if let Some(slot) = out.get_mut(written) {
                    *slot = sat16(rshift_round(res_q6, 6));
                }
                written += 1;
                index_q16 += increment;
            }
            input = &input[n_samples_in..];
            if input.len() > 1 {
                buf.copy_within(n_samples_in..n_samples_in + order, 0);
            } else {
                break;
            }
        }
        self.s_fir32[..order].copy_from_slice(&buf[n_samples_in..n_samples_in + order]);
        written
    }
}

/// `silk_resampler_private_up2_HQ` : suréchantillonnage 2x par passe-tout (`out` = 2 × `input`).
fn up2_hq(s: &mut [i32; MAX_IIR_ORDER], out: &mut [i16], input: &[i16]) {
    let c0 = SILK_RESAMPLER_UP2_HQ_0.map(i32::from);
    let c1 = SILK_RESAMPLER_UP2_HQ_1.map(i32::from);
    for (pair, &sample) in out.as_chunks_mut::<2>().0.iter_mut().zip(input) {
        let in32 = i32::from(sample) << 10;

        // Échantillon pair.
        let y = in32.wrapping_sub(s[0]);
        let x = smulwb(y, c0[0]);
        let out32_1 = s[0].wrapping_add(x);
        s[0] = in32.wrapping_add(x);
        let y = out32_1.wrapping_sub(s[1]);
        let x = smulwb(y, c0[1]);
        let out32_2 = s[1].wrapping_add(x);
        s[1] = out32_1.wrapping_add(x);
        let y = out32_2.wrapping_sub(s[2]);
        let x = smlawb(y, y, c0[2]);
        let out32_1 = s[2].wrapping_add(x);
        s[2] = out32_2.wrapping_add(x);
        pair[0] = sat16(rshift_round(out32_1, 10));

        // Échantillon impair.
        let y = in32.wrapping_sub(s[3]);
        let x = smulwb(y, c1[0]);
        let out32_1 = s[3].wrapping_add(x);
        s[3] = in32.wrapping_add(x);
        let y = out32_1.wrapping_sub(s[4]);
        let x = smulwb(y, c1[1]);
        let out32_2 = s[4].wrapping_add(x);
        s[4] = out32_1.wrapping_add(x);
        let y = out32_2.wrapping_sub(s[5]);
        let x = smlawb(y, y, c1[2]);
        let out32_1 = s[5].wrapping_add(x);
        s[5] = out32_2.wrapping_add(x);
        pair[1] = sat16(rshift_round(out32_1, 10));
    }
}

/// `silk_resampler_private_AR2` : filtre AR d'ordre 2 (sortie Q8).
fn ar2(s: &mut [i32; MAX_IIR_ORDER], out_q8: &mut [i32], input: &[i16], a_q14: &[i16]) {
    let a0 = i32::from(a_q14[0]);
    let a1 = i32::from(a_q14[1]);
    for (o, &sample) in out_q8.iter_mut().zip(input) {
        let out32 = s[0].wrapping_add(i32::from(sample) << 8);
        *o = out32;
        let out32 = out32.wrapping_shl(2);
        s[0] = smlawb(s[1], out32, a0);
        s[1] = smulwb(out32, a1);
    }
}
