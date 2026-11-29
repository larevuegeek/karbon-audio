//! Décodeur AMR-WB (3GPP TS 26.173, G.722.2) : 9 débits de 6,6 à 23,85 kbit/s et bruit de
//! confort, trames de 320 échantillons à 16 kHz (256 à 12,8 kHz en interne). Portage de
//! `pvDecoder_AmrWb` et de l'interface `D_IF_decode` d'opencore-amr : dépaquetage des bits,
//! trames de réinitialisation (« homing »), sorties ramenées à 14 bits.

use super::amr_wb_dtx::{DtxState, WbDtx};
use super::amr_wb_excitation::{
    agc2, dec_acelp_2p_in_64, dec_acelp_4p_in_64, dec_gain2, gain_memory, lagconceal, noise_gen, phase_dispersion, pit_shrp, pred_lt4, preemph,
    scale_signal, voice_factor, GainContext, GainMemory, L_SUBFR,
};
use super::amr_wb_lpc::{interpolate_isp, isf_isp, isp_az, IsfState, M};
use super::amr_wb_ops::{add16, add32, fxp_mul32_by_16b, mac16, msu16, mul16_32, mult16, norm_s, round, shl16, shl32, sub16};
use super::amr_wb_synthesis::{synthesize, SubframeSynthesis, SynthesisState, L_SUBFR16K};
use super::amr_wb_tables::{
    DFH_M12K, DFH_M14K, DFH_M16K, DFH_M18K, DFH_M20K, DFH_M23K, DFH_M24K, DFH_M7K, DFH_M9K, INTERPOL_FRAC, ISF_INIT, ISP_INIT, PRMNOFSF,
    SORT_1265, SORT_1425, SORT_1585, SORT_1825, SORT_1985, SORT_2305, SORT_2385, SORT_660, SORT_885, SORT_SID,
};

pub(super) const L_FRAME: usize = 256;
pub(super) const L_FRAME16K: usize = 320;
pub(super) const NBBITS_7K: i16 = 132;
pub(super) const NBBITS_9K: i16 = 177;
const NBBITS_12K: i16 = 253;
const NBBITS_14K: i16 = 285;
const NBBITS_16K: i16 = 317;
const NBBITS_18K: i16 = 365;
const NBBITS_20K: i16 = 397;
const NBBITS_23K: i16 = 461;
pub(super) const NBBITS_24K: i16 = 477;
const NBBITS_SID: i16 = 35;
const AMR_WB_COMPRESSED: [i16; 10] = [NBBITS_7K, NBBITS_9K, NBBITS_12K, NBBITS_14K, NBBITS_16K, NBBITS_18K, NBBITS_20K, NBBITS_23K, NBBITS_24K, NBBITS_SID];
const PIT_MIN: i16 = 34;
const PIT_FR2: i16 = 128;
const PIT_FR1_9B: i16 = 160;
const PIT_FR1_8B: i16 = 92;
const PIT_MAX: i16 = 231;
const L_INTERPOL: usize = 17;
/// Historique d'excitation.
const HISTORY: usize = PIT_MAX as usize + L_INTERPOL;
const PIT_SHARP: i16 = 27853;
const Q_MAX: i16 = 8;
const EHF_MASK: i16 = 0x0008;

/// Type de trame reçue ; les trames abîmées ne viennent pas du format de stockage, mais d'un
/// transport qui les signale (RTP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum RxFrame {
    SpeechGood,
    SpeechLost,
    SpeechBad,
    SidFirst,
    SidUpdate,
    SidBad,
    NoData,
}

/// Octets de données (sans l'en-tête) d'une trame AMR-WB au format de stockage.
pub(crate) fn amr_wb_frame_bytes(frame_type: u8) -> usize {
    match frame_type {
        0..=9 => (AMR_WB_COMPRESSED[usize::from(frame_type)] as usize).div_ceil(8),
        _ => 0,
    }
}

fn sorting_table(mode: usize) -> &'static [i16] {
    match mode {
        0 => &SORT_660,
        1 => &SORT_885,
        2 => &SORT_1265,
        3 => &SORT_1425,
        4 => &SORT_1585,
        5 => &SORT_1825,
        6 => &SORT_1985,
        7 => &SORT_2305,
        8 => &SORT_2385,
        9 => &SORT_SID,
        _ => &[],
    }
}

/// Lecture séquentielle des bits de la trame (un bit par valeur, ordre des paramètres).
struct Bits<'a> {
    bits: &'a [i16],
    position: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: u32) -> i16 {
        let mut value: i16 = 0;
        for _ in 0..count {
            value = (value << 1) | i16::from(self.bits.get(self.position).copied().unwrap_or(0) != 0);
            self.position += 1;
        }
        value
    }
}

/// Trame de réinitialisation du décodeur : tous les paramètres (ou ceux de la première
/// sous-trame) égaux à ceux de la trame de référence du débit.
fn homing_test(bits: &[i16], mode: usize, nparms: i16) -> bool {
    const HOMING: [&[i16]; 10] = [&DFH_M7K, &DFH_M9K, &DFH_M12K, &DFH_M14K, &DFH_M16K, &DFH_M18K, &DFH_M20K, &DFH_M23K, &DFH_M24K, &DFH_M24K];
    if mode == 9 {
        return false;
    }
    let reference = HOMING[mode.min(9)];
    let mut reader = Bits { bits, position: 0 };
    let mut param = [0i16; 32];
    let count;
    let shift;
    if mode != 8 {
        let mut i = 0;
        let mut j = 0i16;
        let limit = nparms - 15;
        while limit > j {
            param[i] = reader.read(15);
            j += 15;
            i += 1;
        }
        let rest = nparms - j;
        param[i] = reader.read(rest as u32);
        shift = 15 - rest;
        param[i] = shl16(param[i], shift);
        count = i;
    } else {
        for value in &mut param[..10] {
            *value = reader.read(15);
        }
        param[10] = reader.read(15) & 0x61FF;
        for value in &mut param[11..17] {
            *value = reader.read(15);
        }
        param[17] = reader.read(15) & 0xE0FFu16 as i16;
        for value in &mut param[18..24] {
            *value = reader.read(15);
        }
        param[24] = reader.read(15) & 0x7F0F;
        for value in &mut param[25..31] {
            *value = reader.read(15);
        }
        param[31] = shl16(reader.read(8), 7);
        shift = 0;
        count = 31;
    }
    let mut j: i16 = 0;
    let mut i = 0;
    while i < count {
        j = param[i] ^ reference[i];
        if j != 0 {
            break;
        }
        i += 1;
    }
    let mask = shl16(0x7FFF >> shift, shift);
    let tmp = param[i] ^ (reference[i] & mask);
    (j | tmp) == 0
}

pub(crate) struct AmrWbDecoder {
    // Interface (D_IF_decode).
    serial: [i16; NBBITS_24K as usize],
    mode_old: usize,
    prev_mode: usize,
    reset_flag: bool,
    reset_flag_old: bool,
    // Décodeur.
    old_exc: [i16; HISTORY],
    ispold: [i16; M],
    isf: IsfState,
    old_t0: i16,
    first_frame: bool,
    l_gc_thres: i32,
    tilt_code: i16,
    disp_mem: [i16; 8],
    q_old: i16,
    q_subfr: [i16; 4],
    dec_gain: GainMemory,
    lag_hist: [i16; 5],
    seed: i16,
    seed3: i16,
    state: usize,
    prev_bfi: bool,
    vad_hist: i16,
    synthesis: SynthesisState,
    dtx: WbDtx,
}

impl Default for AmrWbDecoder {
    fn default() -> Self {
        let mut isf_buf = [0i16; 3 * M];
        for chunk in isf_buf.as_chunks_mut::<M>().0 {
            chunk.copy_from_slice(&ISF_INIT);
        }
        Self {
            serial: [0; NBBITS_24K as usize],
            mode_old: 0,
            prev_mode: 0,
            reset_flag: false,
            reset_flag_old: true,
            old_exc: [0; HISTORY],
            ispold: ISP_INIT,
            isf: IsfState { past_isfq: [0; M], isfold: ISF_INIT, isf_buf },
            old_t0: 64,
            first_frame: true,
            l_gc_thres: 0,
            tilt_code: 0,
            disp_mem: [0; 8],
            q_old: Q_MAX,
            q_subfr: [Q_MAX; 4],
            dec_gain: gain_memory(),
            lag_hist: [64; 5],
            seed: 21845,
            seed3: 21845,
            state: 0,
            prev_bfi: false,
            vad_hist: 0,
            synthesis: SynthesisState::default(),
            dtx: WbDtx::new(&ISF_INIT),
        }
    }
}

impl AmrWbDecoder {
    /// Réinitialisation partielle (fin d'une trame de bruit de confort).
    fn partial_reset(&mut self) {
        self.old_exc = [0; HISTORY];
        self.isf.past_isfq = [0; M];
        self.old_t0 = 64;
        self.first_frame = true;
        self.l_gc_thres = 0;
        self.tilt_code = 0;
        self.disp_mem = [0; 8];
        self.q_old = Q_MAX;
        self.q_subfr = [Q_MAX; 4];
    }

    /// Réinitialisation complète, sans toucher à l'état de l'interface.
    fn full_reset(&mut self) {
        let interface = (self.serial, self.mode_old, self.prev_mode, self.reset_flag, self.reset_flag_old);
        *self = Self::default();
        (self.serial, self.mode_old, self.prev_mode, self.reset_flag, self.reset_flag_old) = interface;
    }

    /// Dépaquetage (`mime_unsorting`) : bits dans l'ordre des paramètres, type de trame,
    /// débit.
    fn unsort(&mut self, frame_type: usize, data: &[u8]) -> (RxFrame, usize) {
        let size = match frame_type {
            0..=9 => AMR_WB_COMPRESSED[frame_type] as usize,
            _ => 0,
        };
        self.serial[..size].fill(0);
        let table = sorting_table(frame_type);
        for (index, &position) in table.iter().enumerate().take(size) {
            if data.get(index >> 3).is_some_and(|&byte| (byte >> (7 - (index & 7))) & 1 != 0) {
                self.serial[position as usize] = 1;
            }
        }
        let (rx, mode) = match frame_type {
            0..=8 => (RxFrame::SpeechGood, frame_type),
            9 => {
                let sti = data.get(4).is_some_and(|&byte| byte & 0x10 != 0);
                (if sti { RxFrame::SidUpdate } else { RxFrame::SidFirst }, self.prev_mode)
            }
            14 => (RxFrame::SpeechLost, self.prev_mode),
            _ => (RxFrame::NoData, self.prev_mode),
        };
        self.prev_mode = mode;
        (rx, mode)
    }

    /// Décode une trame au format de stockage dans `out` (320 échantillons à 16 kHz).
    pub(crate) fn decode_frame(&mut self, header: u8, data: &[u8], out: &mut [i16; L_FRAME16K]) {
        let (rx, mut mode) = self.unsort(usize::from((header >> 3) & 0x0F), data);
        if matches!(rx, RxFrame::NoData | RxFrame::SpeechLost) {
            mode = self.mode_old;
            self.reset_flag = false;
        } else {
            self.mode_old = mode;
            if self.reset_flag_old {
                self.reset_flag = homing_test(&self.serial, mode, PRMNOFSF[mode.min(8)]);
            }
        }
        if self.reset_flag && self.reset_flag_old {
            out.fill(EHF_MASK);
        } else {
            self.decode(mode, rx, out);
        }
        for value in out.iter_mut() {
            *value &= !3;
        }
        if !self.reset_flag_old {
            self.reset_flag = homing_test(&self.serial, mode, AMR_WB_COMPRESSED[mode]);
        }
        if self.reset_flag {
            self.full_reset();
        }
        self.reset_flag_old = self.reset_flag;
    }

    /// `pvDecoder_AmrWb`.
    fn decode(&mut self, mode: usize, rx: RxFrame, synth16k: &mut [i16; L_FRAME16K]) {
        let nb_bits = AMR_WB_COMPRESSED[mode];
        let serial = self.serial;
        let mut bits = Bits { bits: &serial, position: 0 };
        let new_state = self.dtx.rx_handler(rx);
        let mut exc2 = [0i16; L_FRAME];
        let mut isf = [0i16; M];
        if new_state != DtxState::Speech {
            self.dtx.decode(&mut exc2, new_state, &mut isf, &mut |count| bits.read(count));
        }
        let (bfi, unusable) = match rx {
            RxFrame::SpeechBad => (true, false),
            RxFrame::NoData | RxFrame::SpeechLost => (true, true),
            _ => (false, false),
        };
        if bfi {
            self.state = (self.state + 1).min(6);
        } else {
            self.state >>= 1;
        }
        match self.dtx.global_state {
            DtxState::Dtx => {
                self.state = 5;
                self.prev_bfi = false;
            }
            DtxState::DtxMute => {
                self.state = 5;
                self.prev_bfi = true;
            }
            DtxState::Speech => {}
        }
        if new_state == DtxState::Speech {
            let vad_flag = bits.read(1);
            if !bfi {
                self.vad_hist = if vad_flag == 0 { add16(self.vad_hist, 1) } else { 0 };
            }
        }

        if new_state != DtxState::Speech {
            let mut ispnew = [0i16; M];
            isf_isp(&isf, &mut ispnew);
            let mut aq = [0i16; M + 1];
            isp_az(&ispnew, &mut aq, M, true);
            let isf_tmp = self.isf.isfold;
            for sub_index in 0..4 {
                let hf_isf = interpolate_isf(&isf_tmp, &isf, sub_index);
                let i_subfr = sub_index * L_SUBFR;
                let params = SubframeSynthesis {
                    aq: &aq,
                    q_new: 0,
                    hf_gain_index: 1,
                    hf_isf: &hf_isf,
                    nb_bits,
                    speech: false,
                    bfi,
                    vad_hist: self.vad_hist,
                };
                let start = i_subfr * 5 / 4;
                synthesize(&mut self.synthesis, params, &mut exc2[i_subfr..i_subfr + L_SUBFR], &mut synth16k[start..start + L_SUBFR16K]);
            }
            self.partial_reset();
            self.isf.isfold = isf;
            self.prev_bfi = bfi;
            self.dtx.global_state = new_state;
            return;
        }

        // Excitation : historique puis trame (et un échantillon de plus pour le lissage).
        let mut exc_buffer = [0i16; HISTORY + L_FRAME + 1];
        exc_buffer[..HISTORY].copy_from_slice(&self.old_exc);
        let exc = HISTORY;

        if nb_bits > NBBITS_7K {
            let indices = [bits.read(8), bits.read(8), bits.read(6), bits.read(7), bits.read(7), bits.read(5), bits.read(5)];
            self.isf.decode_46b(&indices, bfi, &mut isf);
        } else {
            let i0 = bits.read(8);
            let i1 = bits.read(8);
            let combined = bits.read(14);
            let i4 = bits.read(6);
            self.isf.decode_36b(&[i0, i1, combined >> 7, combined & 0x7F, i4], bfi, &mut isf);
        }
        let mut ispnew = [0i16; M];
        isf_isp(&isf, &mut ispnew);
        if self.first_frame {
            self.first_frame = false;
            self.ispold = ispnew;
        }
        let mut aq = [0i16; 4 * (M + 1)];
        interpolate_isp(&self.ispold, &ispnew, &INTERPOL_FRAC, &mut aq);
        self.ispold = ispnew;

        // Stabilité des ISF : distance à la trame précédente.
        let mut distance = 0i32;
        for i in 0..M - 1 {
            let tmp = sub16(isf[i], self.isf.isfold[i]);
            distance = mac16(distance, tmp, tmp);
        }
        let tmp = mult16((shl32(distance, 8) >> 16) as i16, 26214);
        let stab_fac = shl16(20480i16.wrapping_sub(tmp), 1).max(0);
        let isf_tmp = self.isf.isfold;
        self.isf.isfold = isf;

        let mut t0: i16;
        let mut t0_frac: i16;
        let mut t0_min: i16 = 0;
        let mut q_new: i16 = 0;
        let mut code = [0i16; L_SUBFR];
        let mut excp = [0i16; L_SUBFR];
        let mut ind = [0i16; 8];
        for sub_index in 0..4 {
            let i_subfr = sub_index * L_SUBFR;
            let mut pit_flag = i_subfr;
            if i_subfr == 2 * L_SUBFR && nb_bits > NBBITS_7K {
                pit_flag = 0;
            }
            if pit_flag == 0 {
                if nb_bits <= NBBITS_9K {
                    let index = bits.read(8);
                    if index < (PIT_FR1_8B - PIT_MIN) * 2 {
                        t0 = PIT_MIN + (index >> 1);
                        t0_frac = shl16(sub16(index, shl16(sub16(t0, PIT_MIN), 1)), 1);
                    } else {
                        t0 = add16(index, PIT_FR1_8B - (PIT_FR1_8B - PIT_MIN) * 2);
                        t0_frac = 0;
                    }
                } else {
                    let mut index = bits.read(9);
                    if index < (PIT_FR2 - PIT_MIN) * 4 {
                        t0 = PIT_MIN + (index >> 2);
                        t0_frac = sub16(index, shl16(sub16(t0, PIT_MIN), 2));
                    } else if index < ((PIT_FR2 - PIT_MIN) << 2) + ((PIT_FR1_9B - PIT_FR2) << 1) {
                        index -= (PIT_FR2 - PIT_MIN) << 2;
                        t0 = PIT_FR2 + (index >> 1);
                        t0_frac = shl16(sub16(index, shl16(sub16(t0, PIT_FR2), 1)), 1);
                    } else {
                        t0 = add16(index, PIT_FR1_9B - (PIT_FR2 - PIT_MIN) * 4 - (PIT_FR1_9B - PIT_FR2) * 2);
                        t0_frac = 0;
                    }
                }
                t0_min = (t0 - 8).max(PIT_MIN);
                let mut t0_max = t0_min + 15;
                if t0_max > PIT_MAX {
                    t0_max = PIT_MAX;
                    t0_min = PIT_MAX - 15;
                }
                let _ = t0_max;
            } else if nb_bits <= NBBITS_9K {
                let index = bits.read(5);
                t0 = t0_min + (index >> 1);
                t0_frac = shl16(sub16(index, shl16(t0 - t0_min, 1)), 1);
            } else {
                let index = bits.read(6);
                t0 = t0_min + (index >> 2);
                t0_frac = sub16(index, shl16(t0 - t0_min, 2));
            }
            if bfi {
                let gain_hist = self.dec_gain;
                lagconceal(&gain_hist[17..22], &self.lag_hist, &mut t0, self.old_t0, &mut self.seed3, unusable);
                t0_frac = 0;
            }
            pred_lt4(&mut exc_buffer, exc + i_subfr, t0, t0_frac, L_SUBFR + 1);
            let select = if unusable {
                1
            } else if nb_bits <= NBBITS_9K {
                0
            } else {
                bits.read(1)
            };
            if select == 0 {
                for (i, value) in code.iter_mut().enumerate() {
                    let at = exc + i_subfr + i;
                    let mut tmp = i32::from(exc_buffer[at - 1]) + i32::from(exc_buffer[at + 1]);
                    tmp *= 5898;
                    tmp += i32::from(exc_buffer[at]) * 20972;
                    *value = round(tmp << 1);
                }
                exc_buffer[exc + i_subfr..exc + i_subfr + L_SUBFR].copy_from_slice(&code);
            }

            // Innovation.
            if unusable {
                for value in code.iter_mut() {
                    *value = noise_gen(&mut self.seed) >> 3;
                }
            } else if nb_bits <= NBBITS_7K {
                dec_acelp_2p_in_64(bits.read(12), &mut code);
            } else {
                let layout: (&[u32], i16) = match nb_bits {
                    NBBITS_9K => (&[5, 5, 5, 5], 20),
                    NBBITS_12K => (&[9, 9, 9, 9], 36),
                    NBBITS_14K => (&[13, 13, 9, 9], 44),
                    NBBITS_16K => (&[13, 13, 13, 13], 52),
                    NBBITS_18K => (&[2, 2, 2, 2, 14, 14, 14, 14], 64),
                    NBBITS_20K => (&[10, 10, 2, 2, 10, 10, 14, 14], 72),
                    _ => (&[11, 11, 11, 11, 11, 11, 11, 11], 88),
                };
                for (slot, &count) in ind.iter_mut().zip(layout.0) {
                    *slot = bits.read(count);
                }
                dec_acelp_4p_in_64(&ind, layout.1, &mut code);
            }
            preemph(&mut code, self.tilt_code);
            let lag = if t0_frac > 2 { t0 + 1 } else { t0 };
            pit_shrp(&mut code, lag, PIT_SHARP);

            // Gains.
            let index = bits.read(if nb_bits <= NBBITS_9K { 6 } else { 7 });
            let ctx = GainContext { bfi, prev_bfi: self.prev_bfi, state: self.state, unusable, vad_hist: self.vad_hist };
            let (gain_pit, l_gain_code) = dec_gain2(index, if nb_bits <= NBBITS_9K { 6 } else { 7 }, &code, ctx, &mut self.dec_gain);

            // Mise à l'échelle de l'excitation (meilleure précision des sous-trames faibles).
            let limit = self.q_subfr.iter().copied().min().unwrap().min(Q_MAX);
            q_new = 0;
            let mut tmp = l_gain_code;
            while tmp < 0x0800_0000 && q_new < limit {
                tmp <<= 1;
                q_new += 1;
            }
            let gain_code = round(tmp);
            scale_signal(&mut exc_buffer[exc + i_subfr - HISTORY..exc + i_subfr + L_SUBFR], q_new - self.q_old);
            self.q_old = q_new;
            if !bfi {
                self.lag_hist.copy_within(0..4, 1);
                self.lag_hist[0] = t0;
                self.old_t0 = t0;
            }

            let current = exc + i_subfr;
            let mut exc2_sub = [0i16; L_SUBFR];
            for i in 0..L_SUBFR {
                let value = exc_buffer[current + i];
                exc2_sub[i] = ((i32::from(value) + 4 * i32::from(value != i16::MAX)) >> 3) as i16;
            }
            let pit_sharp = if nb_bits <= NBBITS_9K {
                let pit_sharp = shl16(gain_pit, 1);
                if pit_sharp > 16384 {
                    for i in 0..L_SUBFR {
                        let tmp = mult16(exc2_sub[i], pit_sharp);
                        excp[i] = round(mul16_32(tmp, gain_pit) >> 1);
                    }
                }
                pit_sharp
            } else {
                0
            };
            let voice_fac = voice_factor(&exc2_sub, -3, gain_pit, &code, gain_code);
            self.tilt_code = (voice_fac >> 2) + 8192;
            exc2_sub.copy_from_slice(&exc_buffer[current..current + L_SUBFR]);
            let mut max: i16 = 1;
            for i in 0..L_SUBFR {
                let tmp = shl32(mul16_32(code[i], gain_code), 5);
                let tmp = shl32(mac16(tmp, exc_buffer[current + i], gain_pit), 1);
                let value = round(tmp);
                exc_buffer[current + i] = value;
                let value = value.wrapping_sub(i16::from(value < 0));
                max |= value ^ (value >> 15);
            }
            let tmp = add16(norm_s(max), q_new) - 1;
            self.q_subfr.copy_within(0..3, 1);
            self.q_subfr[0] = tmp;
            let dispersion_mode = if nb_bits <= NBBITS_7K {
                0
            } else if nb_bits <= NBBITS_9K {
                1
            } else {
                2
            };
            phase_dispersion((l_gain_code >> 16) as i16, gain_pit, &mut code, dispersion_mode, &mut self.disp_mem);

            // Amélioration du bruit : gain de l'innovation lissé dans les trames stables.
            let fac = mult16(stab_fac, 16384 - (voice_fac >> 1));
            let mut threshold = l_gain_code;
            if threshold < self.l_gc_thres {
                threshold = threshold.wrapping_add(fxp_mul32_by_16b(l_gain_code, 6226) << 1);
                if threshold > self.l_gc_thres {
                    threshold = self.l_gc_thres;
                }
            } else {
                threshold = fxp_mul32_by_16b(l_gain_code, 27536) << 1;
                if threshold < self.l_gc_thres {
                    threshold = self.l_gc_thres;
                }
            }
            self.l_gc_thres = threshold;
            let l_gain_code = fxp_mul32_by_16b(l_gain_code, i32::from(32767 - fac)) << 1;
            let l_gain_code = add32(l_gain_code, fxp_mul32_by_16b(threshold, i32::from(fac)) << 1);
            let tmp = (voice_fac >> 3) + 4096;
            let gain_code = round(shl32(l_gain_code, q_new));
            for i in 0..L_SUBFR {
                let neighbours = match i {
                    0 => code[1],
                    _ if i == L_SUBFR - 1 => code[L_SUBFR - 2],
                    _ => code[i + 1].wrapping_add(code[i - 1]),
                };
                let value = msu16(i32::from(code[i]) << 16, neighbours, tmp);
                let value = shl32(mul16_32(round(value), gain_code), 5);
                let value = shl32(mac16(value, exc2_sub[i], gain_pit), 1);
                exc2_sub[i] = round(value);
            }
            if nb_bits <= NBBITS_9K && pit_sharp > 16384 {
                for i in 0..L_SUBFR {
                    excp[i] = add16(excp[i], exc2_sub[i]);
                }
                agc2(&exc2_sub, &mut excp);
                exc2_sub = excp;
            }
            let hf_isf = if nb_bits <= NBBITS_7K {
                interpolate_isf(&isf_tmp, &isf, sub_index)
            } else {
                self.synthesis.mem_syn_hf[..4].fill(0);
                [0; M]
            };
            let corr_gain = if nb_bits >= NBBITS_24K { bits.read(4) } else { 0 };
            let params = SubframeSynthesis {
                aq: &aq[sub_index * (M + 1)..(sub_index + 1) * (M + 1)],
                q_new,
                hf_gain_index: corr_gain,
                hf_isf: &hf_isf,
                nb_bits,
                speech: true,
                bfi,
                vad_hist: self.vad_hist,
            };
            let start = i_subfr + (i_subfr >> 2);
            synthesize(&mut self.synthesis, params, &mut exc2_sub, &mut synth16k[start..start + L_SUBFR16K]);
        }
        self.old_exc.copy_from_slice(&exc_buffer[L_FRAME..L_FRAME + HISTORY]);
        let frame_exc = &mut exc_buffer[exc..exc + L_FRAME];
        scale_signal(frame_exc, -q_new);
        self.dtx.activity_update(&isf, frame_exc);
        self.dtx.global_state = new_state;
        self.prev_bfi = bfi;
    }
}

/// ISF interpolées de la sous-trame `sub_index` (bande haute à 6,6 kbit/s).
fn interpolate_isf(old: &[i16; M], new: &[i16; M], sub_index: usize) -> [i16; M] {
    let frac = INTERPOL_FRAC[sub_index];
    let mut out = [0i16; M];
    for i in 0..M {
        let tmp = mul16_32(old[i], sub16(32767, frac));
        out[i] = round(mac16(tmp, new[i], frac));
    }
    out
}
