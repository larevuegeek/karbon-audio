//! AMR-NB : gains du dictionnaire adaptatif et de l'innovation. Le gain de l'innovation est
//! prédit d'après l'énergie des sous-trames précédentes (MA d'ordre 4) puis corrigé par la
//! valeur transmise ; en cas de trame perdue, gains atténués d'après leur médiane récente.

use super::amr_nb_tables::{PRED, PRED_MR122, QUA_GAIN_CODE, QUA_GAIN_PITCH, TABLE_GAIN_HIGHRATES, TABLE_GAIN_LOWRATES, TABLE_GAIN_MR475};
use super::amr_nb_codebook::L_SUBFR;
use super::amr_ops::{
    add, l_add, l_mult, l_shl, l_shr, l_sub, log2, log2_norm, mpy_32_16, mult, norm_l, pow2, round, shl, shr_r, sub, MAX_32, MIN_32,
};
use super::Mode;

const MEAN_ENER_MR122: i32 = 783_741;
const MIN_ENERGY: i16 = -14336;
const MIN_ENERGY_MR122: i16 = -2381;

/// Énergies quantifiées des quatre sous-trames précédentes.
#[derive(Debug, Clone, Copy)]
pub(super) struct GcPred {
    past_qua_en: [i16; 4],
    past_qua_en_mr122: [i16; 4],
}

impl Default for GcPred {
    fn default() -> Self {
        Self { past_qua_en: [MIN_ENERGY; 4], past_qua_en_mr122: [MIN_ENERGY_MR122; 4] }
    }
}

impl GcPred {
    /// Gain prédit de l'innovation `code` : (exposant, fraction) de 2^x ; en 7,95 kbit/s,
    /// aussi l'énergie de l'innovation.
    pub(super) fn predict(&self, mode: Mode, code: &[i16; L_SUBFR]) -> (i16, i16) {
        let mut ener_code: i32 = 0;
        for &value in code {
            ener_code = ener_code.wrapping_add((i32::from(value) * i32::from(value)) >> 3);
        }
        ener_code = ener_code.wrapping_shl(4);
        if ener_code < 0 {
            ener_code = MAX_32;
        }
        if mode == Mode::Mr122 {
            let ener_code = (i32::from(round(ener_code)) * 26214) << 1;
            let (exp, frac) = log2(ener_code);
            let ener_code = ((i32::from(exp) - 30) << 16).wrapping_add(i32::from(frac) << 1);
            let mut ener = MEAN_ENER_MR122;
            for i in 0..4 {
                ener = l_add(ener, (i32::from(self.past_qua_en_mr122[i]) * i32::from(PRED_MR122[i])) << 1);
            }
            let temp1 = l_sub(ener, ener_code);
            let exp_gcode0 = (temp1 >> 17) as i16;
            let temp2 = i32::from(exp_gcode0) << 15;
            return (exp_gcode0, ((temp1 >> 2) - temp2) as i16);
        }
        let exp_code = norm_l(ener_code);
        let ener_code = l_shl(ener_code, exp_code);
        let (exp, frac) = log2_norm(ener_code, exp_code);
        let temp2 = (i32::from(exp) * -24660) << 1;
        let mut tmp = (i32::from(frac) * -24660) >> 15;
        if tmp & 0x0001_0000 != 0 {
            tmp |= 0xFFFF_0000u32 as i32;
        }
        let mut tmp = l_add(tmp << 1, temp2);
        let offset = match mode {
            Mode::Mr795 => 17062 << 7,
            Mode::Mr74 => 32588 << 6,
            Mode::Mr67 => 32268 << 6,
            _ => 16678 << 7,
        };
        tmp = l_add(tmp, offset);
        tmp = if tmp > 0x001F_FFFF {
            MAX_32
        } else if tmp < -2_097_152 {
            MIN_32
        } else {
            tmp << 10
        };
        for i in 0..4 {
            tmp = l_add(tmp, (i32::from(PRED[i]) * i32::from(self.past_qua_en[i])) << 1);
        }
        let gcode0 = (tmp >> 16) as i16;
        let tmp = (i32::from(gcode0) * if mode == Mode::Mr74 { 5439 } else { 5443 }) << 1;
        let tmp = tmp >> 8;
        let exp_gcode0 = (tmp >> 16) as i16;
        (exp_gcode0, l_sub(tmp >> 1, i32::from(exp_gcode0) << 15) as i16)
    }

    /// Énergies imposées par le bruit de confort.
    pub(super) fn set_energies(&mut self, qua_ener: i16, qua_ener_mr122: i16) {
        self.past_qua_en = [qua_ener; 4];
        self.past_qua_en_mr122 = [qua_ener_mr122; 4];
    }

    pub(super) fn update(&mut self, qua_ener_mr122: i16, qua_ener: i16) {
        self.past_qua_en.copy_within(0..3, 1);
        self.past_qua_en_mr122.copy_within(0..3, 1);
        self.past_qua_en_mr122[0] = qua_ener_mr122;
        self.past_qua_en[0] = qua_ener;
    }

    /// Moyennes des énergies passées, bornées (trames perdues).
    fn average_limited(&self) -> (i16, i16) {
        let average = |values: &[i16; 4], floor: i16| {
            let mut sum: i16 = 0;
            for &value in values {
                sum = add(sum, value);
            }
            let sum = if sum < 0 { (sum >> 2) | 0xC000u16 as i16 } else { sum >> 2 };
            sum.max(floor)
        };
        (average(&self.past_qua_en_mr122, MIN_ENERGY_MR122), average(&self.past_qua_en, MIN_ENERGY))
    }
}

pub(super) fn d_gain_pitch(mode: Mode, index: i16) -> i16 {
    let gain = QUA_GAIN_PITCH[index as usize];
    if mode == Mode::Mr122 { gain & !3 } else { gain }
}

/// Gain de l'innovation quantifié seul (7,95 et 12,2 kbit/s).
pub(super) fn d_gain_code(pred: &mut GcPred, mode: Mode, index: i16, code: &[i16; L_SUBFR]) -> i16 {
    let (exp, frac) = pred.predict(mode, code);
    let entry = &QUA_GAIN_CODE[3 * (index & 31) as usize..][..3];
    let gain = if mode == Mode::Mr122 {
        let gcode0 = shl(pow2(exp, frac) as i16, 4);
        shl(mult(gcode0, entry[0]), 1)
    } else {
        let gcode0 = pow2(14, frac) as i16;
        (l_shr(l_mult(entry[0], gcode0), sub(9, exp)) >> 16) as i16
    };
    pred.update(entry[1], entry[2]);
    gain
}

/// Gains conjoints (adaptatif et innovation) : (gain_pit, gain_code).
pub(super) fn dec_gain(pred: &mut GcPred, mode: Mode, index: i16, code: &[i16; L_SUBFR], even_subframe: bool) -> (i16, i16) {
    let mut index = shl(index, 2);
    let (gain_pit, g_code, qua_ener_mr122, qua_ener);
    if matches!(mode, Mode::Mr102 | Mode::Mr74 | Mode::Mr67) {
        let entry = &TABLE_GAIN_HIGHRATES[index as usize..][..4];
        (gain_pit, g_code, qua_ener_mr122, qua_ener) = (entry[0], entry[1], entry[2], entry[3]);
    } else if mode == Mode::Mr475 {
        index += i16::from(!even_subframe) << 1;
        let limit = (TABLE_GAIN_MR475.len() - 2) as i16;
        if index > limit {
            index = limit;
        }
        let entry = &TABLE_GAIN_MR475[index as usize..][..2];
        gain_pit = entry[0];
        g_code = entry[1];
        let (exp, frac) = log2(i32::from(g_code));
        let exp = exp - 12;
        qua_ener_mr122 = add(shr_r(frac, 5), shl(exp, 10));
        qua_ener = round(l_shl(mpy_32_16(exp, frac, 24660), 13));
    } else {
        let entry = &TABLE_GAIN_LOWRATES[index as usize..][..4];
        (gain_pit, g_code, qua_ener_mr122, qua_ener) = (entry[0], entry[1], entry[2], entry[3]);
    }
    let (exp, frac) = pred.predict(mode, code);
    let gcode0 = pow2(14, frac) as i16;
    let gain_code = (l_shr(l_mult(g_code, gcode0), 10 - exp) >> 16) as i16;
    pred.update(qua_ener_mr122, qua_ener);
    (gain_pit, gain_code)
}

/// Médiane de `values` (sélection répétée du maximum, comme opencore).
fn gmed_n(values: &[i16]) -> i16 {
    let mut work = [0i16; 9];
    work[..values.len()].copy_from_slice(values);
    let mut order = [0usize; 9];
    let mut index = 0;
    for slot in order.iter_mut().take(values.len()) {
        let mut max = -32767;
        for (j, &value) in work[..values.len()].iter().enumerate() {
            if value >= max {
                max = value;
                index = j;
            }
        }
        work[index] = -32768;
        *slot = index;
    }
    values[order[values.len() >> 1]]
}

/// Masquage du gain adaptatif.
#[derive(Debug, Clone, Copy)]
pub(super) struct EcGainPitch {
    pbuf: [i16; 5],
    past_gain_pit: i16,
    prev_gp: i16,
}

impl Default for EcGainPitch {
    fn default() -> Self {
        Self { pbuf: [1640; 5], past_gain_pit: 0, prev_gp: 16384 }
    }
}

impl EcGainPitch {
    pub(super) fn conceal(&self, state: usize) -> i16 {
        const PDOWN: [i16; 7] = [32767, 32112, 32112, 26214, 9830, 6553, 6553];
        let mut tmp = gmed_n(&self.pbuf);
        if sub(tmp, self.past_gain_pit) > 0 {
            tmp = self.past_gain_pit;
        }
        mult(tmp, PDOWN[state])
    }

    pub(super) fn update(&mut self, bfi: bool, prev_bf: bool, gain_pitch: &mut i16) {
        if !bfi {
            if prev_bf && sub(*gain_pitch, self.prev_gp) > 0 {
                *gain_pitch = self.prev_gp;
            }
            self.prev_gp = *gain_pitch;
        }
        self.past_gain_pit = *gain_pitch;
        if sub(self.past_gain_pit, 16384) > 0 {
            self.past_gain_pit = 16384;
        }
        self.pbuf.copy_within(1..5, 0);
        self.pbuf[4] = self.past_gain_pit;
    }
}

/// Masquage du gain de l'innovation.
#[derive(Debug, Clone, Copy)]
pub(super) struct EcGainCode {
    gbuf: [i16; 5],
    past_gain_code: i16,
    prev_gc: i16,
}

impl Default for EcGainCode {
    fn default() -> Self {
        Self { gbuf: [1; 5], past_gain_code: 0, prev_gc: 1 }
    }
}

impl EcGainCode {
    pub(super) fn conceal(&self, pred: &mut GcPred, state: usize) -> i16 {
        const CDOWN: [i16; 7] = [32767, 32112, 32112, 32112, 32112, 32112, 22937];
        let mut tmp = gmed_n(&self.gbuf);
        if sub(tmp, self.past_gain_code) > 0 {
            tmp = self.past_gain_code;
        }
        let gain = mult(tmp, CDOWN[state]);
        let (mr122, other) = pred.average_limited();
        pred.update(mr122, other);
        gain
    }

    pub(super) fn update(&mut self, bfi: bool, prev_bf: bool, gain_code: &mut i16) {
        if !bfi {
            if prev_bf && sub(*gain_code, self.prev_gc) > 0 {
                *gain_code = self.prev_gc;
            }
            self.prev_gc = *gain_code;
        }
        self.past_gain_code = *gain_code;
        self.gbuf.copy_within(1..5, 0);
        self.gbuf[4] = *gain_code;
    }
}
