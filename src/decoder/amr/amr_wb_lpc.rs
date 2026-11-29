//! AMR-WB : fréquences spectrales d'immittance (ISF) d'ordre 16, déquantifiées en deux
//! étages (46 bits, ou 36 bits à 6,6 kbit/s) avec prédiction MA, puis converties en
//! coefficients de prédiction et interpolées par sous-trame ; extrapolation à l'ordre 20
//! pour la bande haute ; filtres de synthèse 16 bits et double précision.

use super::amr_wb_ops::{
    add16, add32, div16, fxp_mac, fxp_mul32_by_16b, int32_to_dpf, mac16, mpy_dpf_32, mul16_32, mult16, norm_s, normalize, round, shl16,
    shl32, shr_rnd, sub16, sub32,
};
use super::amr_wb_tables::{
    DICO1_ISF, DICO1_ISF_NOISE, DICO21_ISF, DICO21_ISF_36B, DICO22_ISF, DICO22_ISF_36B, DICO23_ISF, DICO23_ISF_36B, DICO24_ISF, DICO25_ISF,
    DICO2_ISF, DICO2_ISF_NOISE, DICO3_ISF_NOISE, DICO4_ISF_NOISE, DICO5_ISF_NOISE, MEAN_ISF, MEAN_ISF_NOISE, TABLE,
};

pub(super) const M: usize = 16;
pub(super) const M16K: usize = 20;
const ISF_GAP: i16 = 128;
const L_MEANBUF: usize = 3;

pub(super) fn reorder_isf(isf: &mut [i16], min_dist: i16) {
    let mut isf_min = min_dist;
    for i in 0..isf.len() - 1 {
        if isf[i] < isf_min {
            isf[i] = isf_min;
        }
        isf_min = add16(isf[i], min_dist);
    }
}

/// État de la déquantification : résidu précédent, ISF de la trame précédente, mémoire des
/// trois dernières ISF (trames perdues).
pub(super) struct IsfState {
    pub past_isfq: [i16; M],
    pub isfold: [i16; M],
    pub isf_buf: [i16; L_MEANBUF * M],
}

impl IsfState {
    fn conceal(&mut self, isf_q: &mut [i16; M]) {
        const MU: i16 = 10923;
        const ALPHA: i16 = 29491;
        const ONE_ALPHA: i16 = (32768 - 29491) as i16;
        let mut ref_isf = [0i16; M];
        for i in 0..M {
            let mut tmp = mul16_32(MEAN_ISF[i], 8192);
            for j in 0..L_MEANBUF {
                tmp = mac16(tmp, self.isf_buf[j * M + i], 8192);
            }
            ref_isf[i] = round(tmp);
        }
        for i in 0..M {
            isf_q[i] = add16(mult16(ALPHA, self.isfold[i]), mult16(ONE_ALPHA, ref_isf[i]));
        }
        for i in 0..M {
            let tmp = add16(ref_isf[i], mult16(self.past_isfq[i], MU));
            self.past_isfq[i] = sub16(isf_q[i], tmp) >> 1;
        }
    }

    fn remember(&mut self, isf_q: &[i16; M]) {
        self.isf_buf.copy_within(0..(L_MEANBUF - 1) * M, M);
        self.isf_buf[..M].copy_from_slice(isf_q);
    }

    /// 46 bits (7 index).
    pub(super) fn decode_46b(&mut self, indices: &[i16; 7], bfi: bool, isf_q: &mut [i16; M]) {
        const MU: i32 = 10923;
        if !bfi {
            let i0 = indices[0] as usize;
            let i1 = indices[1] as usize;
            for i in 0..9 {
                isf_q[i] = DICO1_ISF[i0 * 9 + i];
            }
            for i in 0..7 {
                isf_q[i + 9] = DICO2_ISF[i1 * 7 + i];
            }
            for i in 0..3 {
                isf_q[i] = isf_q[i].wrapping_add(DICO21_ISF[indices[2] as usize * 3 + i]);
                isf_q[i + 3] = isf_q[i + 3].wrapping_add(DICO22_ISF[indices[3] as usize * 3 + i]);
                isf_q[i + 6] = isf_q[i + 6].wrapping_add(DICO23_ISF[indices[4] as usize * 3 + i]);
                isf_q[i + 9] = isf_q[i + 9].wrapping_add(DICO24_ISF[indices[5] as usize * 3 + i]);
                isf_q[i + 12] = isf_q[i + 12].wrapping_add(DICO25_ISF[((indices[6] as usize) << 2) + i]);
            }
            isf_q[15] = isf_q[15].wrapping_add(DICO25_ISF[((indices[6] as usize) << 2) + 3]);
            for i in 0..M {
                let tmp = isf_q[i];
                isf_q[i] = isf_q[i].wrapping_add(MEAN_ISF[i]);
                isf_q[i] = isf_q[i].wrapping_add(((MU * i32::from(self.past_isfq[i])) >> 15) as i16);
                self.past_isfq[i] = tmp;
            }
            self.remember(isf_q);
        } else {
            self.conceal(isf_q);
        }
        reorder_isf(isf_q, ISF_GAP);
    }

    /// 36 bits (5 index, 6,6 kbit/s).
    pub(super) fn decode_36b(&mut self, indices: &[i16; 5], bfi: bool, isf_q: &mut [i16; M]) {
        const MU: i16 = 10923;
        if !bfi {
            for i in 0..9 {
                isf_q[i] = DICO1_ISF[indices[0] as usize * 9 + i];
            }
            for i in 0..7 {
                isf_q[i + 9] = add16(DICO2_ISF[indices[1] as usize * 7 + i], DICO23_ISF_36B[indices[4] as usize * 7 + i]);
            }
            for i in 0..5 {
                isf_q[i] = add16(isf_q[i], DICO21_ISF_36B[indices[2] as usize * 5 + i]);
            }
            for i in 0..4 {
                isf_q[i + 5] = add16(isf_q[i + 5], DICO22_ISF_36B[((indices[3] as usize) << 2) + i]);
            }
            for i in 0..M {
                let tmp = isf_q[i];
                isf_q[i] = add16(tmp, MEAN_ISF[i]);
                isf_q[i] = add16(isf_q[i], mult16(MU, self.past_isfq[i]));
                self.past_isfq[i] = tmp;
            }
            self.remember(isf_q);
        } else {
            self.conceal(isf_q);
        }
        reorder_isf(isf_q, ISF_GAP);
    }
}

/// ISF du bruit de confort (trame SID).
pub(super) fn disf_ns(indices: &[i16; 5], isf_q: &mut [i16; M]) {
    let index = |k: usize| indices[k] as usize;
    isf_q[0] = DICO1_ISF_NOISE[index(0) << 1];
    isf_q[1] = DICO1_ISF_NOISE[(index(0) << 1) + 1];
    for i in 0..3 {
        isf_q[i + 2] = DICO2_ISF_NOISE[index(1) * 3 + i];
        isf_q[i + 5] = DICO3_ISF_NOISE[index(2) * 3 + i];
    }
    for i in 0..4 {
        isf_q[i + 8] = DICO4_ISF_NOISE[(index(3) << 2) + i];
        isf_q[i + 12] = DICO5_ISF_NOISE[(index(4) << 2) + i];
    }
    for i in 0..M {
        isf_q[i] = add16(isf_q[i], MEAN_ISF_NOISE[i]);
    }
    reorder_isf(isf_q, ISF_GAP);
}

/// ISF → ISP (cosinus), ordre `isp.len()` ; `isf` et `isp` peuvent être le même tampon.
pub(super) fn isf_isp(isf: &[i16], isp: &mut [i16]) {
    let m = isp.len();
    let mut values = [0i16; M16K];
    values[..m].copy_from_slice(&isf[..m]);
    values[m - 1] = shl16(values[m - 1], 1);
    for i in 0..m {
        let index = (values[i] >> 7) as usize;
        let offset = values[i] & 0x7F;
        let tmp = mul16_32(TABLE[index + 1] - TABLE[index], offset);
        isp[i] = add16(TABLE[index], (tmp >> 8) as i16);
    }
}

/// Polynôme des ISP pairs ou impairs (`n` racines), en Q23 (Q21 à 16 kHz).
fn get_isp_pol(isp: &[i16], first: usize, n: usize, f: &mut [i32], high: bool) {
    let (one, shift) = if high { (0x0020_0000, 7) } else { (0x0080_0000, 9) };
    f[0] = one;
    f[1] = -(i32::from(isp[first]) << shift);
    let mut k = first + 2;
    for i in 2..=n {
        f[i] = f[i - 2];
        let mut index = i;
        for _ in 1..i {
            let t0 = shl32(fxp_mul32_by_16b(f[index - 1], i32::from(isp[k])), 2);
            f[index] = f[index].wrapping_sub(t0).wrapping_add(f[index - 2]);
            index -= 1;
        }
        f[index] = f[index].wrapping_sub(i32::from(isp[k]) << shift);
        k += 2;
    }
}

/// ISP → coefficients de prédiction (`m + 1`, Q12), avec mise à l'échelle adaptative.
pub(super) fn isp_az(isp: &[i16], a: &mut [i16], m: usize, adaptive_scaling: bool) {
    let nc = m >> 1;
    let mut f1 = [0i32; M16K / 2 + 1];
    let mut f2 = [0i32; M16K / 2];
    if nc > 8 {
        get_isp_pol(isp, 0, nc, &mut f1, true);
        for value in &mut f1[..=nc] {
            *value = shl32(*value, 2);
        }
        get_isp_pol(isp, 1, nc - 1, &mut f2, true);
        for value in &mut f2[..nc] {
            *value = shl32(*value, 2);
        }
    } else {
        get_isp_pol(isp, 0, nc, &mut f1, false);
        get_isp_pol(isp, 1, nc - 1, &mut f2, false);
    }
    for i in (2..nc).rev() {
        f2[i] = f2[i].wrapping_sub(f2[i - 2]);
    }
    let last = i32::from(isp[m - 1]);
    for i in 0..nc {
        let t0 = fxp_mul32_by_16b(f1[i], last) << 1;
        let t1 = fxp_mul32_by_16b(f2[i], last) << 1;
        f1[i] = f1[i].wrapping_add(t0);
        f2[i] = f2[i].wrapping_sub(t1);
    }
    a[0] = 4096;
    let mut tmax = 1i32;
    let round_shift = |t0: i32, shift: u32| ((t0 >> shift) + ((t0 >> (shift - 1)) & 1)) as i16;
    let mut j = m - 1;
    for i in 1..nc {
        let t0 = add32(f1[i], f2[i]);
        let t1 = t0.wrapping_sub(i32::from(t0 < 0));
        tmax |= t1 ^ (t1 >> 31);
        a[i] = round_shift(t0, 12);
        let t0 = sub32(f1[i], f2[i]);
        let t1 = t0.wrapping_sub(i32::from(t0 < 0));
        tmax |= t1 ^ (t1 >> 31);
        a[j] = round_shift(t0, 12);
        j -= 1;
    }
    let q = if adaptive_scaling { 4 - normalize(tmax) } else { 0 };
    let q_sug = if q > 0 {
        let q_sug = (12 + q) as u32;
        let mut j = m - 1;
        for i in 1..nc {
            a[i] = round_shift(add32(f1[i], f2[i]), q_sug);
            a[j] = round_shift(sub32(f1[i], f2[i]), q_sug);
            j -= 1;
        }
        a[0] >>= q;
        q_sug
    } else {
        12
    };
    let q = if q > 0 { q } else { 0 };
    let t0 = (((i64::from(f1[nc]) * i64::from(isp[m - 1])) >> 16) as i32) << 1;
    let t0 = add32(f1[nc], t0);
    a[nc] = round_shift(t0, q_sug);
    a[m] = shr_rnd(isp[m - 1], 3 + q);
}

/// LPC des 4 sous-trames, ISP interpolés.
pub(super) fn interpolate_isp(isp_old: &[i16; M], isp_new: &[i16; M], frac: &[i16; 4], az: &mut [i16]) {
    let mut isp = [0i16; M];
    for k in 0..3 {
        let fac_new = frac[k];
        let fac_old = add16(sub16(32767, fac_new), 1);
        for i in 0..M {
            let tmp = mul16_32(isp_old[i], fac_old);
            isp[i] = round(mac16(tmp, isp_new[i], fac_new));
        }
        isp_az(&isp, &mut az[k * (M + 1)..], M, false);
    }
    isp_az(isp_new, &mut az[3 * (M + 1)..], M, false);
}

/// Pondération `a[i]·γ^i`.
pub(super) fn weight_lpc(a: &[i16], ap: &mut [i16], gamma: i16, m: usize) {
    ap[0] = a[0];
    let mut fac = gamma;
    for i in 1..m {
        ap[i] = (fxp_mac(a[i], fac, 0x4000) >> 15) as i16;
        fac = (fxp_mac(fac, gamma, 0x4000) >> 15) as i16;
    }
    ap[m] = (fxp_mac(a[m], fac, 0x4000) >> 15) as i16;
}

/// Filtre de synthèse 1/A(z) d'ordre `m` sur 16 bits ; `input == None` : en place.
pub(super) fn wb_syn_filt(a: &[i16], m: usize, input: Option<&[i16]>, output: &mut [i16], mem: &mut [i16], update: bool) {
    let len = output.len();
    let mut history = [0i16; M16K];
    history[..m].copy_from_slice(&mem[..m]);
    for n in 0..len {
        let x = input.map_or(output[n], |input| input[n]);
        let mut sum = -(i32::from(x) << 11);
        for k in 1..=m {
            let past = if n >= k { output[n - k] } else { history[m + n - k] };
            sum = fxp_mac(past, a[k], sum);
        }
        output[n] = round(shl32(sum, 4).wrapping_neg());
    }
    if update {
        mem[..m].copy_from_slice(&output[len - m..]);
    }
}

/// Synthèse en double précision (hi, lo) de l'excitation mise à l'échelle par `q_new` ;
/// `hi` et `lo` contiennent `m` valeurs passées avant les `exc.len()` nouvelles.
pub(super) fn syn_filt_32(a: &[i16], m: usize, exc: &[i16], q_new: i16, hi: &mut [i16], lo: &mut [i16]) {
    let a0 = (9 - q_new) as u32;
    for n in 0..exc.len() {
        let mut sum_lo = 0i32;
        let mut sum_hi = 0i32;
        for k in 1..=m {
            sum_lo = fxp_mac(lo[m + n - k], a[k], sum_lo);
            sum_hi = fxp_mac(hi[m + n - k], a[k], sum_hi);
        }
        let mut t = sum_lo.wrapping_neg() >> 11;
        t = t.wrapping_add(i32::from(exc[n]).wrapping_shl(a0));
        t = t.wrapping_sub(sum_hi << 1);
        let t = shl32(t, 3);
        hi[m + n] = (t >> 16) as i16;
        lo[m + n] = ((t >> 4) - ((t >> 16) << 12)) as i16;
    }
}

/// Extrapolation des ISF d'ordre 16 à 20 (bande haute à 6,6 kbit/s), puis conversion en ISP.
pub(super) fn isf_extrapolation(hf_isf: &mut [i16; M16K]) {
    const INV_LENGTH: i16 = 2731;
    let mut diff = [0i16; M - 2];
    hf_isf[M16K - 1] = hf_isf[M - 1];
    for i in 1..M - 1 {
        diff[i - 1] = sub16(hf_isf[i], hf_isf[i - 1]);
    }
    let mut tmp32 = 0i32;
    for i in 3..M - 1 {
        tmp32 = mac16(tmp32, diff[i - 1], INV_LENGTH);
    }
    let mean = round(tmp32);
    let mut tmp = 0i16;
    for &value in &diff {
        if value > tmp {
            tmp = value;
        }
    }
    let exp = norm_s(tmp);
    for value in diff.iter_mut() {
        *value = shl16(*value, exp);
    }
    let mean = shl16(mean, exp);
    let mut corr = [0i32; 3];
    for (lag, value) in corr.iter_mut().enumerate() {
        for i in 7..M - 2 {
            let tmp2 = sub16(diff[i], mean);
            let tmp3 = sub16(diff[i - 2 - lag], mean);
            let (hi, lo) = int32_to_dpf(mul16_32(tmp2, tmp3));
            *value = add32(*value, mpy_dpf_32(hi, lo, hi, lo));
        }
    }
    let mut max_corr = if corr[0] > corr[1] { 0 } else { 1 };
    if corr[2] > corr[max_corr] {
        max_corr = 2;
    }
    let max_corr = max_corr + 1;
    for i in M - 1..M16K - 1 {
        let tmp = sub16(hf_isf[i - 1 - max_corr], hf_isf[i - 2 - max_corr]);
        hf_isf[i] = add16(hf_isf[i - 1], tmp);
    }
    let mut tmp = sub16(hf_isf[2], add16(hf_isf[4], hf_isf[3]));
    tmp = mult16(tmp, 5461).wrapping_add(20390);
    if tmp > 19456 {
        tmp = 19456;
    }
    let tmp = sub16(tmp, hf_isf[M - 2]);
    let tmp2 = sub16(hf_isf[M16K - 2], hf_isf[M - 2]);
    let exp2 = norm_s(tmp2);
    let exp = norm_s(tmp) - 1;
    // Décalages négatifs : comme le C sur x86 (compte masqué sur 5 bits, puis 16 bits).
    let tmp = (i32::from(tmp).wrapping_shl(exp as u32)) as i16;
    let tmp2 = (i32::from(tmp2).wrapping_shl(exp2 as u32)) as i16;
    let coeff = div16(tmp, tmp2);
    let exp = exp2 - exp;
    let mut isf_diff = [0i16; M16K - M];
    for i in M - 1..M16K - 1 {
        let tmp = mult16(sub16(hf_isf[i], hf_isf[i - 1]), coeff);
        isf_diff[i - (M - 1)] = shl16(tmp, exp);
    }
    for i in M..M16K - 1 {
        let (current, previous) = (i - (M - 1), i - M);
        let sum = isf_diff[current].wrapping_add(isf_diff[previous]).wrapping_sub(1280);
        if sum < 0 {
            if isf_diff[current] > isf_diff[previous] {
                isf_diff[previous] = 1280 - isf_diff[current];
            } else {
                isf_diff[current] = 1280 - isf_diff[previous];
            }
        }
    }
    for i in M - 1..M16K - 1 {
        hf_isf[i] = add16(hf_isf[i - 1], isf_diff[i - (M - 1)]);
    }
    for value in hf_isf.iter_mut().take(M16K - 1) {
        *value = mult16(*value, 26214);
    }
    let copy = *hf_isf;
    isf_isp(&copy, hf_isf);
}
