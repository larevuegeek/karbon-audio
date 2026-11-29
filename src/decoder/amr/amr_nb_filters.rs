//! AMR-NB : filtres LPC d'ordre 10 (synthèse, résidu, pondération), conversion LSP → LPC et
//! interpolation par sous-trame, puis post-traitement de la sortie (post-filtre formantique,
//! contrôle de gain, passe-haut). Arithmétique 32 bits des boucles d'opencore, sans
//! saturation intermédiaire.

use super::amr_nb_codebook::L_SUBFR;
use super::amr_nb_tables::{GAMMA3, GAMMA3_MR122, GAMMA4, GAMMA4_MR122, SLOPE, TABLE};
use super::amr_ops::{div_s, inv_sqrt, l_add, l_mult, l_shl, l_shr, mult, norm_l, round, sub, MAX_16, MAX_32, MIN_16, MIN_32};
use super::Mode;

pub(super) const M: usize = 10;
pub(super) const MP1: usize = M + 1;
pub(super) const L_FRAME: usize = 160;

/// Filtre de synthèse 1/A(z) : `y[n] = (x[n]·a0 − Σ a[j]·y[n−j] + 2^11) >> 12`, saturé
/// comme opencore. `input == None` : filtrage en place. `mem` : 10 sorties passées ;
/// mises à jour si `update`.
pub(super) fn syn_filt(a: &[i16], input: Option<&[i16]>, output: &mut [i16], mem: &mut [i16; M], update: bool) {
    let len = output.len();
    let mut history = [0i16; M];
    history.copy_from_slice(mem);
    for n in 0..len {
        let x = input.map_or(output[n], |input| input[n]);
        let mut sum = 0x800i32.wrapping_add(i32::from(x) * i32::from(a[0]));
        for j in 1..=M {
            let past = if n >= j { output[n - j] } else { history[M + n - j] };
            sum = sum.wrapping_sub(i32::from(a[j]) * i32::from(past));
        }
        output[n] = if (sum.wrapping_add(1 << 27) as u32) < 0x0FFF_FFFF {
            (sum >> 12) as i16
        } else if sum > 0x07FF_FFFF {
            MAX_16
        } else {
            MIN_16
        };
    }
    if update {
        mem.copy_from_slice(&output[len - M..]);
    }
}

/// Résidu du filtre A(z) : `signal[base + n]` précédé de 10 échantillons d'historique.
pub(super) fn residu(a: &[i16], signal: &[i16], base: usize, residual: &mut [i16]) {
    for (n, out) in residual.iter_mut().enumerate() {
        let mut sum: i32 = 0x800;
        for k in 0..=M {
            sum = sum.wrapping_add(i32::from(a[k]) * i32::from(signal[base + n - k]));
        }
        *out = (sum >> 12) as i16;
    }
}

/// Coefficients pondérés `a[i]·fac[i−1]`.
pub(super) fn weight_ai(a: &[i16], fac: &[i16; M], out: &mut [i16; MP1]) {
    out[0] = a[0];
    for i in 1..=M {
        out[i] = ((i32::from(a[i]) * i32::from(fac[i - 1]) + 0x4000) >> 15) as i16;
    }
}

/// Polynôme d'un sous-ensemble (pairs ou impairs) des LSP.
fn get_lsp_pol(lsp: &[i16], first: usize) -> [i32; 6] {
    let mut f = [0i32; 6];
    f[0] = 0x0100_0000;
    f[1] = (-i32::from(lsp[first])) << 10;
    let mut k = first + 2;
    for i in 2..=5 {
        f[i] = f[i - 2];
        let mut index = i;
        for _ in 1..i {
            let (hi, lo) = ((f[index - 1] >> 16) as i16, ((f[index - 1] >> 1) - ((f[index - 1] >> 16) << 15)) as i16);
            let t0 = (i32::from(hi) * i32::from(lsp[k])).wrapping_add((i32::from(lo) * i32::from(lsp[k])) >> 15);
            f[index] = f[index].wrapping_add(f[index - 2]).wrapping_sub(t0 << 2);
            index -= 1;
        }
        f[index] = f[index].wrapping_sub(i32::from(lsp[k]) << 10);
        k += 2;
    }
    f
}

/// LSP → coefficients de prédiction (11, Q12).
pub(super) fn lsp_az(lsp: &[i16; M], a: &mut [i16]) {
    let mut f1 = get_lsp_pol(lsp, 0);
    let mut f2 = get_lsp_pol(lsp, 1);
    for i in (1..=5).rev() {
        f1[i] = f1[i].wrapping_add(f1[i - 1]);
        f2[i] = f2[i].wrapping_sub(f2[i - 1]);
    }
    a[0] = 4096;
    for i in 1..=5 {
        let t0 = f1[i].wrapping_add(f2[i]).wrapping_add(1 << 12);
        let t1 = f1[i].wrapping_sub(f2[i]).wrapping_add(1 << 12);
        a[i] = (t0 >> 13) as i16;
        a[11 - i] = (t1 >> 13) as i16;
    }
}

/// LPC des 4 sous-trames, LSP interpolés entre la trame précédente et la courante.
pub(super) fn int_lpc_1to3(lsp_old: &[i16; M], lsp_new: &[i16; M], az: &mut [i16; 4 * MP1]) {
    let mut lsp = [0i16; M];
    for i in 0..M {
        lsp[i] = lsp_old[i].wrapping_sub(lsp_old[i] >> 2).wrapping_add(lsp_new[i] >> 2);
    }
    lsp_az(&lsp, &mut az[..MP1]);
    for i in 0..M {
        lsp[i] = (lsp_new[i] >> 1).wrapping_add(lsp_old[i] >> 1);
    }
    lsp_az(&lsp, &mut az[MP1..2 * MP1]);
    for i in 0..M {
        lsp[i] = lsp_new[i].wrapping_sub(lsp_new[i] >> 2).wrapping_add(lsp_old[i] >> 2);
    }
    lsp_az(&lsp, &mut az[2 * MP1..3 * MP1]);
    lsp_az(lsp_new, &mut az[3 * MP1..]);
}

/// 12,2 kbit/s : deux jeux de LSP par trame (sous-trames 2 et 4), interpolés pour 1 et 3.
pub(super) fn int_lpc_1and3(lsp_old: &[i16; M], lsp_mid: &[i16; M], lsp_new: &[i16; M], az: &mut [i16; 4 * MP1]) {
    let mut lsp = [0i16; M];
    for i in 0..M {
        lsp[i] = (lsp_old[i] >> 1).wrapping_add(lsp_mid[i] >> 1);
    }
    lsp_az(&lsp, &mut az[..MP1]);
    lsp_az(lsp_mid, &mut az[MP1..2 * MP1]);
    for i in 0..M {
        lsp[i] = (lsp_mid[i] >> 1).wrapping_add(lsp_new[i] >> 1);
    }
    lsp_az(&lsp, &mut az[2 * MP1..3 * MP1]);
    lsp_az(lsp_new, &mut az[3 * MP1..]);
}

pub(super) fn lsf_lsp(lsf: &[i16; M], lsp: &mut [i16; M]) {
    for i in 0..M {
        let index = (lsf[i] >> 8) as usize;
        let offset = i32::from(lsf[i] & 0xFF);
        let delta = ((i32::from(TABLE[index + 1]) - i32::from(TABLE[index])) * offset) >> 8;
        lsp[i] = TABLE[index].wrapping_add(delta as i16);
    }
}

pub(super) fn lsp_lsf(lsp: &[i16; M], lsf: &mut [i16; M]) {
    let mut index = 63usize;
    for i in (0..M).rev() {
        let value = lsp[i];
        while TABLE[index] < value {
            index -= 1;
        }
        let tmp = (i32::from(value) - i32::from(TABLE[index])) * i32::from(SLOPE[index]);
        let tmp = (tmp + 0x800) >> 12;
        lsf[i] = (tmp as i16).wrapping_add((index as i16) << 8);
    }
}

/// Écart minimal entre LSF consécutives.
pub(super) fn reorder_lsf(lsf: &mut [i16; M], min_dist: i16) {
    let mut lsf_min = min_dist;
    for value in lsf.iter_mut() {
        if *value < lsf_min {
            *value = lsf_min;
            lsf_min = lsf_min.wrapping_add(min_dist);
        } else {
            lsf_min = value.wrapping_add(min_dist);
        }
    }
}

/// Énergie (L_mac saturée) ; si elle sature, celle du signal divisé par 4.
fn energy_new(signal: &[i16]) -> i32 {
    let mut sum = 0i32;
    for &value in signal {
        sum = super::amr_ops::l_mac(sum, value, value);
    }
    if sum != MAX_32 {
        return sum >> 4;
    }
    let mut sum = 0i32;
    for &value in signal {
        let value = value >> 2;
        sum = super::amr_ops::l_mac(sum, value, value);
    }
    sum
}

/// Gain de normalisation de `sig_out` sur l'énergie de `sig_in` (excitation renforcée).
pub(super) fn agc2(sig_in: &[i16], sig_out: &mut [i16]) {
    let s = energy_new(sig_out);
    if s == 0 {
        return;
    }
    let mut exp = norm_l(s) - 1;
    let gain_out = round(l_shl(s, exp));
    let s = energy_new(sig_in);
    let g0 = if s == 0 {
        0
    } else {
        let i = norm_l(s);
        let gain_in = round(l_shl(s, i));
        exp -= i;
        let s = i32::from(div_s(gain_out, gain_in));
        let s = if s > 0x00FF_FFFF {
            MAX_32
        } else if s < -16_777_216 {
            MIN_32
        } else {
            s << 7
        };
        let s = inv_sqrt(l_shr(s, exp));
        let tmp = if s > 0x003F_FFFF {
            MAX_32
        } else if s < -4_194_304 {
            MIN_32
        } else {
            s << 9
        };
        round(tmp)
    };
    for value in sig_out.iter_mut().rev() {
        let tmp = l_mult(*value, g0);
        *value = if tmp > 0x0FFF_FFFF {
            MAX_16
        } else if tmp < -268_435_456 {
            MIN_16
        } else {
            (tmp >> 13) as i16
        };
    }
}

/// Post-filtre : filtre formantique A(z/γ3)/A(z/γ4), compensation de pente, contrôle de
/// gain lissé.
pub(super) struct PostFilter {
    res2: [i16; L_SUBFR],
    mem_syn_pst: [i16; M],
    synth_buf: [i16; M + L_FRAME],
    past_gain: i16,
    mem_pre: i16,
}

impl Default for PostFilter {
    fn default() -> Self {
        Self { res2: [0; L_SUBFR], mem_syn_pst: [0; M], synth_buf: [0; M + L_FRAME], past_gain: 4096, mem_pre: 0 }
    }
}

const L_H: usize = 22;
const MU: i16 = 26214;
const AGC_FAC: i16 = 29491;

impl PostFilter {
    pub(super) fn filter(&mut self, mode: Mode, syn: &mut [i16; L_FRAME], az: &[i16; 4 * MP1]) {
        self.synth_buf[M..].copy_from_slice(syn);
        let (gamma3, gamma4) = if matches!(mode, Mode::Mr122 | Mode::Mr102) { (&GAMMA3_MR122, &GAMMA4_MR122) } else { (&GAMMA3, &GAMMA4) };
        for sub_index in 0..4 {
            let i_subfr = sub_index * L_SUBFR;
            let a = &az[sub_index * MP1..(sub_index + 1) * MP1];
            let mut ap3 = [0i16; MP1];
            let mut ap4 = [0i16; MP1];
            weight_ai(a, gamma3, &mut ap3);
            weight_ai(a, gamma4, &mut ap4);
            residu(&ap3, &self.synth_buf, M + i_subfr, &mut self.res2);

            // Réponse impulsionnelle du filtre, pour la compensation de pente.
            let mut h = [0i16; L_H];
            h[..MP1].copy_from_slice(&ap3);
            let mut zero = [0i16; M];
            syn_filt(&ap4, None, &mut h, &mut zero, false);
            let mut energy = 0i32;
            for i in (0..L_H).rev() {
                let product = i32::from(h[i]) * i32::from(h[i]);
                if product == 0x4000_0000 {
                    break;
                }
                energy = l_add(energy, product << 1);
            }
            let temp1 = (energy >> 16) as i16;
            let mut correlation = 0i32;
            for i in (0..L_H - 1).rev() {
                let product = i32::from(h[i]) * i32::from(h[i + 1]);
                if product == 0x4000_0000 {
                    break;
                }
                correlation = l_add(correlation, product << 1);
            }
            let mut temp2 = (correlation >> 16) as i16;
            if temp2 <= 0 {
                temp2 = 0;
            } else {
                let mut tmp = (i32::from(temp2) * i32::from(MU)) >> 15;
                if tmp & 0x0001_0000 != 0 {
                    tmp |= 0xFFFF_0000u32 as i32;
                }
                temp2 = div_s(tmp as i16, temp1);
            }
            self.preemphasis(temp2);
            syn_filt(&ap4, Some(&self.res2), &mut syn[i_subfr..i_subfr + L_SUBFR], &mut self.mem_syn_pst, true);
            self.agc(M + i_subfr, &mut syn[i_subfr..i_subfr + L_SUBFR]);
        }
        self.synth_buf.copy_within(L_FRAME..L_FRAME + M, 0);
    }

    fn preemphasis(&mut self, g: i16) {
        let last = self.res2[L_SUBFR - 1];
        for i in (1..L_SUBFR).rev() {
            self.res2[i] = sub(self.res2[i], mult(g, self.res2[i - 1]));
        }
        self.res2[0] = sub(self.res2[0], mult(g, self.mem_pre));
        self.mem_pre = last;
    }

    /// Gain lissé ramenant l'énergie de la sortie à celle de `synth_buf[start..]`.
    fn agc(&mut self, start: usize, sig_out: &mut [i16]) {
        let s = energy_new(sig_out);
        if s == 0 {
            self.past_gain = 0;
            return;
        }
        let mut exp = norm_l(s) - 1;
        let gain_out = round(l_shl(s, exp));
        let s = energy_new(&self.synth_buf[start..start + sig_out.len()]);
        let g0 = if s == 0 {
            0
        } else {
            let i = norm_l(s);
            let gain_in = round(s.wrapping_shl(i as u32));
            exp -= i;
            let s = i32::from(div_s(gain_out, gain_in)).wrapping_shl(7);
            let s = inv_sqrt(l_shr(s, exp));
            let i = (s.wrapping_shl(9).wrapping_add(0x8000) >> 16) as i16;
            ((i32::from(i) * i32::from(32767 - AGC_FAC)) >> 15) as i16
        };
        let mut gain = self.past_gain;
        for value in sig_out.iter_mut() {
            gain = (((i32::from(gain) * i32::from(AGC_FAC)) >> 15) as i16).wrapping_add(g0);
            *value = (((i32::from(*value) * i32::from(gain)) << 1) >> 13) as i16;
        }
        self.past_gain = gain;
    }
}

/// Passe-haut de sortie (coupure à 60 Hz) avec gain ×2, en double précision.
#[derive(Debug, Default)]
pub(super) struct PostProcess {
    y2_hi: i16,
    y2_lo: i16,
    y1_hi: i16,
    y1_lo: i16,
    x0: i16,
    x1: i16,
}

impl PostProcess {
    pub(super) fn process(&mut self, signal: &mut [i16]) {
        const B: [i32; 3] = [7699, -15398, 7699];
        const A: [i32; 3] = [8192, 15836, -7667];
        for value in signal.iter_mut() {
            let x2 = self.x1;
            self.x1 = self.x0;
            self.x0 = *value;
            let mut tmp = i32::from(self.y1_hi) * A[1];
            tmp = tmp.wrapping_add((i32::from(self.y1_lo) * A[1]) >> 15);
            tmp = tmp.wrapping_add(i32::from(self.y2_hi) * A[2]);
            tmp = tmp.wrapping_add((i32::from(self.y2_lo) * A[2]) >> 15);
            tmp = tmp.wrapping_add(i32::from(self.x0) * B[0]);
            tmp = tmp.wrapping_add(i32::from(self.x1) * B[1]);
            tmp = tmp.wrapping_add(i32::from(x2) * B[2]);
            let tmp = l_shl(tmp, 3);
            *value = round(l_shl(tmp, 1));
            self.y2_hi = self.y1_hi;
            self.y2_lo = self.y1_lo;
            self.y1_hi = (tmp >> 16) as i16;
            self.y1_lo = ((tmp >> 1) - (i32::from(self.y1_hi) << 15)) as i16;
        }
    }
}
