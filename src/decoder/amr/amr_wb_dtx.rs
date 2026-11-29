//! AMR-WB : transmission discontinue. Bruit de confort entre les trames SID : ISF et énergie
//! interpolées, tremblement optionnel, excitation pseudo-aléatoire à l'énergie voulue.

use super::amr_wb_decoder::{RxFrame, L_FRAME};
use super::amr_wb_excitation::noise_gen;
use super::amr_wb_lpc::{disf_ns, M};
use super::amr_wb_ops::{
    add16, add32, deposit_h, div16, dot_product12, extract_h, log_2, mac16, mul16_32, mult16, mult16_r, normalize, one_ov_sqrt_norm,
    power_of_2, shl16, sub16, sub32,
};

const DTX_HIST_SIZE: usize = 8;
const DTX_MAX_EMPTY_THRESH: i16 = 50;
const DTX_ELAPSED_FRAMES_THRESH: i16 = 24 + 7 - 1;
const DTX_HANG_CONST: i16 = 7;
const RANDOM_INITSEED: i16 = 21845;
const ISF_GAP: i16 = 128;
const ISF_DITH_GAP: i16 = 448;
const ISF_FACTOR_LOW: i16 = 256;
const ISF_FACTOR_STEP: i16 = 2;
const GAIN_FACTOR: i16 = 75;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DtxState {
    Speech,
    Dtx,
    DtxMute,
}

pub(super) struct WbDtx {
    since_last_sid: i16,
    true_sid_period_inv: i16,
    log_en: i16,
    old_log_en: i16,
    cng_seed: i16,
    hist_ptr: usize,
    isf: [i16; M],
    isf_old: [i16; M],
    isf_hist: [i16; M * DTX_HIST_SIZE],
    log_en_hist: [i16; DTX_HIST_SIZE],
    hangover_count: i16,
    elapsed_count: i16,
    sid_frame: bool,
    valid_data: bool,
    hangover_added: bool,
    pub(super) global_state: DtxState,
    data_updated: bool,
    dither_seed: i16,
    cn_dith: bool,
}

impl WbDtx {
    pub(super) fn new(isf_init: &[i16; M]) -> Self {
        let mut isf_hist = [0i16; M * DTX_HIST_SIZE];
        for chunk in isf_hist.as_chunks_mut::<M>().0 {
            chunk.copy_from_slice(isf_init);
        }
        Self {
            since_last_sid: 0,
            true_sid_period_inv: 1 << 13,
            log_en: 3500,
            old_log_en: 3500,
            cng_seed: RANDOM_INITSEED,
            hist_ptr: 0,
            isf: *isf_init,
            isf_old: *isf_init,
            isf_hist,
            log_en_hist: [3500; DTX_HIST_SIZE],
            hangover_count: DTX_HANG_CONST,
            elapsed_count: 32767,
            sid_frame: false,
            valid_data: false,
            hangover_added: false,
            global_state: DtxState::Speech,
            data_updated: false,
            dither_seed: RANDOM_INITSEED,
            cn_dith: false,
        }
    }

    pub(super) fn rx_handler(&mut self, frame: RxFrame) -> DtxState {
        let sid = matches!(frame, RxFrame::SidFirst | RxFrame::SidUpdate | RxFrame::SidBad);
        let mut new_state;
        if sid
            || (matches!(self.global_state, DtxState::Dtx | DtxState::DtxMute)
                && matches!(frame, RxFrame::NoData | RxFrame::SpeechBad | RxFrame::SpeechLost))
        {
            new_state = DtxState::Dtx;
            if self.global_state == DtxState::DtxMute && matches!(frame, RxFrame::SidBad | RxFrame::SidFirst | RxFrame::SpeechLost | RxFrame::NoData) {
                new_state = DtxState::DtxMute;
            }
            self.since_last_sid = add16(self.since_last_sid, 1);
            if self.since_last_sid > DTX_MAX_EMPTY_THRESH {
                new_state = DtxState::DtxMute;
            }
        } else {
            new_state = DtxState::Speech;
            self.since_last_sid = 0;
        }
        if !self.data_updated && frame == RxFrame::SidUpdate {
            self.elapsed_count = 0;
        }
        self.elapsed_count = add16(self.elapsed_count, 1);
        self.hangover_added = false;
        let enc_dtx = sid || frame == RxFrame::NoData;
        if !enc_dtx {
            self.hangover_count = DTX_HANG_CONST;
        } else if self.elapsed_count > DTX_ELAPSED_FRAMES_THRESH {
            self.hangover_added = true;
            self.elapsed_count = 0;
            self.hangover_count = 0;
        } else if self.hangover_count == 0 {
            self.elapsed_count = 0;
        } else {
            self.hangover_count -= 1;
        }
        if new_state != DtxState::Speech {
            self.sid_frame = false;
            self.valid_data = false;
            match frame {
                RxFrame::SidFirst => self.sid_frame = true,
                RxFrame::SidUpdate => {
                    self.sid_frame = true;
                    self.valid_data = true;
                }
                RxFrame::SidBad => {
                    self.sid_frame = true;
                    self.hangover_added = false;
                }
                _ => {}
            }
        }
        new_state
    }

    /// Bruit de confort : excitation de la trame dans `exc2`, ISF dans `isf`. `bits` : les
    /// bits de la trame SID et la position de lecture.
    pub(super) fn decode(&mut self, exc2: &mut [i16; L_FRAME], new_state: DtxState, isf: &mut [i16; M], read: &mut dyn FnMut(u32) -> i16) {
        if self.hangover_added && self.sid_frame {
            let mut ptr = self.hist_ptr + 1;
            if ptr == DTX_HIST_SIZE {
                ptr = 0;
            }
            self.isf_hist.copy_within(self.hist_ptr * M..(self.hist_ptr + 1) * M, ptr * M);
            self.log_en_hist[ptr] = self.log_en_hist[self.hist_ptr];
            self.log_en = 0;
            let mut sums = [0i32; M];
            for i in 0..DTX_HIST_SIZE {
                self.log_en = add16(self.log_en, self.log_en_hist[i]);
                for (j, sum) in sums.iter_mut().enumerate() {
                    *sum = add32(*sum, i32::from(self.isf_hist[i * M + j]));
                }
            }
            self.log_en >>= 1;
            self.log_en = self.log_en.wrapping_add(1024);
            if self.log_en < 0 {
                self.log_en = 0;
            }
            for j in 0..M {
                self.isf[j] = (sums[j] >> 3) as i16;
            }
        }
        if self.sid_frame {
            self.isf_old = self.isf;
            self.old_log_en = self.log_en;
            if self.valid_data {
                let length = self.since_last_sid.min(32);
                self.true_sid_period_inv = if length >= 2 { div16(1 << 10, shl16(length, 10)) } else { 1 << 14 };
                let indices = [read(6), read(6), read(6), read(5), read(5)];
                disf_ns(&indices, &mut self.isf);
                let log_en_index = read(6);
                self.cn_dith = read(1) != 0;
                self.log_en = mult16(shl16(log_en_index, 15 - 6), 12483);
                if !self.data_updated || self.global_state == DtxState::Speech {
                    self.isf_old = self.isf;
                    self.old_log_en = self.log_en;
                }
            }
        }
        if self.sid_frame && self.valid_data {
            self.since_last_sid = 0;
        }
        let int_fac = mult16(shl16(self.since_last_sid, 10), self.true_sid_period_inv).min(1024);
        let int_fac = shl16(int_fac, 4);
        let mut log_en_int = mul16_32(int_fac, self.log_en);
        for i in 0..M {
            isf[i] = mult16(int_fac, self.isf[i]);
        }
        let int_fac = 16384i16.wrapping_sub(int_fac);
        log_en_int = mac16(log_en_int, int_fac, self.old_log_en);
        for i in 0..M {
            isf[i] = add16(isf[i], mult16(int_fac, self.isf_old[i]));
            isf[i] = shl16(isf[i], 1);
        }
        if self.cn_dith {
            self.dithering(isf, &mut log_en_int);
        }
        let log_en_int = log_en_int >> 9;
        let exponent = extract_h(log_en_int);
        let mantissa = (sub32(log_en_int, deposit_h(exponent)) >> 1) as i16;
        let level32 = power_of_2(exponent.wrapping_add(15), mantissa);
        let exp0 = normalize(level32);
        let level = (level32.wrapping_shl(exp0 as u32) >> 16) as i16;
        let exp0 = 15 - exp0;
        for value in exc2.iter_mut() {
            *value = noise_gen(&mut self.cng_seed) >> 4;
        }
        let (energy, exp) = dot_product12(exc2, exc2, L_FRAME);
        let (energy, exp) = one_ov_sqrt_norm(energy, exp);
        let gain = mult16(level, extract_h(energy));
        let exp = exp + exp0 + 4;
        for value in exc2.iter_mut() {
            *value = shl16(mult16(*value, gain), exp);
        }
        if new_state == DtxState::DtxMute {
            let length = self.since_last_sid.min(32);
            self.true_sid_period_inv = div16(1 << 10, shl16(length, 10));
            self.since_last_sid = 0;
            self.old_log_en = self.log_en;
            self.log_en = self.log_en.wrapping_sub(64).max(0);
        }
        if self.sid_frame && (self.valid_data || self.hangover_added) {
            self.since_last_sid = 0;
            self.data_updated = true;
        }
    }

    fn dithering(&mut self, isf: &mut [i16; M], log_en_int: &mut i32) {
        let random = |seed: &mut i16| (noise_gen(seed) >> 1).wrapping_add(noise_gen(seed) >> 1);
        let rand_dith = random(&mut self.dither_seed);
        *log_en_int = add32(*log_en_int, mul16_32(rand_dith, GAIN_FACTOR));
        if *log_en_int < 0 {
            *log_en_int = 0;
        }
        let mut dither_fac = ISF_FACTOR_LOW;
        let rand_dith = random(&mut self.dither_seed);
        let temp = add16(isf[0], mult16_r(rand_dith, dither_fac));
        isf[0] = if temp < ISF_GAP { ISF_GAP } else { temp };
        for i in 1..M - 1 {
            dither_fac = add16(dither_fac, ISF_FACTOR_STEP);
            let rand_dith = random(&mut self.dither_seed);
            let temp = add16(isf[i], mult16_r(rand_dith, dither_fac));
            if sub16(temp, isf[i - 1]) < ISF_DITH_GAP {
                isf[i] = isf[i - 1].wrapping_add(ISF_DITH_GAP);
            } else {
                isf[i] = temp;
            }
        }
        if isf[M - 2] > 16384 {
            isf[M - 2] = 16384;
        }
    }

    /// Historique hors silence : ISF et énergie de l'excitation de la trame.
    pub(super) fn activity_update(&mut self, isf: &[i16; M], exc: &[i16]) {
        self.hist_ptr += 1;
        if self.hist_ptr == DTX_HIST_SIZE {
            self.hist_ptr = 0;
        }
        self.isf_hist[self.hist_ptr * M..(self.hist_ptr + 1) * M].copy_from_slice(isf);
        let mut energy = 0i32;
        for &value in &exc[..L_FRAME] {
            energy = mac16(energy, value, value);
        }
        let (exp, frac) = log_2(energy >> 1);
        let log_en = shl16(exp, 7).wrapping_add(frac >> 8).wrapping_sub(1024);
        self.log_en_hist[self.hist_ptr] = log_en;
    }
}
