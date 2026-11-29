//! Parametric Stereo (ISO/IEC 14496-3, 8.6.4) : à partir du signal QMF mono du SBR, banc
//! hybride (20 ou 34 bandes de paramètres), décorrélation par passe-tout fractionnaires avec
//! réduction des transitoires, mélange IID/ICC (et IPD/OPD) interpolé par enveloppe, puis
//! synthèse hybride des deux canaux QMF.
//!
//! Le traitement suit celui de la référence flottante (FFmpeg) là où elle s'écarte du texte de
//! la norme, pour un rendu équivalent : banc hybride sans retard (le signal QMF porte six
//! intervalles d'anticipation), lissage des phases toujours actif, signe des phases des
//! premières sous-bandes hybrides.

use super::aac_ps_data::{PS_MAX_BANDS, PS_MAX_ENVELOPES, PS_MAX_PHASE_BANDS, PsData};
use super::aac_ps_tables::{
    F_CENTER_34, K_TO_I_20, K_TO_I_34, PROTO_20_Q2, PROTO_20_Q8, PROTO_34_Q4, PROTO_34_Q8, PROTO_34_Q12,
};
use super::aac_qmf::Complex;
use super::aac_sbr_hf::X_SLOTS;
use std::f64::consts::{FRAC_1_SQRT_2, PI, SQRT_2};
use std::sync::OnceLock;

const SLOTS: usize = 32;
/// Sous-bandes hybrides : 71 (20 bandes) ou 91 (34 bandes).
const MAX_HYBRID: usize = 91;
const MAX_DELAY: usize = 14;
const LINKS: usize = 3;
const MAX_AP_DELAY: usize = 5;
const ALLPASS_BANDS: [usize; 2] = [30, 50];
const PAR_BANDS: [usize; 2] = [20, 34];
const PHASE_BANDS: [usize; 2] = [11, 17];
const HYBRID_BANDS: [usize; 2] = [71, 91];
const DECAY_CUTOFF: [i32; 2] = [10, 32];
const SHORT_DELAY_BAND: [usize; 2] = [42, 62];
/// Fréquences centrales des 10 sous-bandes hybrides à 20 bandes, en 1/8 de bande QMF
/// (déduites des facteurs de phase du code 3GPP TS 26.410).
const F_CENTER_20: [i8; 10] = [-3, -1, 1, 3, 5, 7, 10, 14, 18, 22];
/// Quantification inverse des ICC (norme, 8.6.4.6.2) ; ½·arccos vérifié contre `alphas` du
/// 3GPP TS 26.410.
const ICC_INVQ: [f64; 8] = [1.0, 0.937, 0.84118, 0.60092, 0.36764, 0.0, -0.589, -1.0];
/// Pas IID en dB (norme, 8.6.4.6.2) : 15 grossiers puis 31 fins ; √(2 / (1 + c²)) vérifié
/// contre `scaleFactors` et `scaleFactorsFine` du 3GPP TS 26.410.
const IID_DB: [i8; 46] = [
    -25, -18, -14, -10, -7, -4, -2, 0, 2, 4, 7, 10, 14, 18, 25, //
    -50, -45, -40, -35, -30, -25, -22, -19, -16, -13, -10, -8, -6, -4, -2, 0, 2, 4, 6, 8, 10, 13, 16,
    19, 22, 25, 30, 35, 40, 45, 50,
];

type Filter = [Complex; 7];

struct PsTables {
    /// Matrices de mélange A (ICC < 3) et B, par IID puis ICC : h11, h12, h21, h22.
    mix_a: [[[f32; 4]; 8]; 46],
    mix_b: [[[f32; 4]; 8]; 46],
    /// Phases lissées sur trois trames, index 64 × p0 + 8 × p1 + p2.
    smooth: [Complex; 512],
    f20_8: [Filter; 8],
    f34_12: [Filter; 12],
    f34_8: [Filter; 8],
    f34_4: [Filter; 4],
    fract_allpass: [[[Complex; LINKS]; 50]; 2],
    phi_fract: [[Complex; 50]; 2],
}

fn filters<const N: usize>(proto: &[f32; 7]) -> [Filter; N] {
    std::array::from_fn(|q| {
        std::array::from_fn(|n| {
            let theta = 2.0 * PI * (q as f64 + 0.5) * (n as f64 - 6.0) / N as f64;
            let p = f64::from(proto[n]);
            [(p * theta.cos()) as f32, (p * -theta.sin()) as f32]
        })
    })
}

fn tables() -> &'static PsTables {
    static TABLES: OnceLock<PsTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut mix_a = [[[0.0f32; 4]; 8]; 46];
        let mut mix_b = [[[0.0f32; 4]; 8]; 46];
        for (iid, &db) in IID_DB.iter().enumerate() {
            let c = 10f64.powf(f64::from(db) / 20.0) as f32;
            let c1 = SQRT_2 as f32 / (1.0 + c * c).sqrt();
            let c2 = c * c1;
            for icc in 0..8 {
                let alpha = 0.5 * ICC_INVQ[icc].acos() as f32;
                let beta = alpha * (c1 - c2) * FRAC_1_SQRT_2 as f32;
                mix_a[iid][icc] = [c2 * (beta + alpha).cos(), c1 * (beta - alpha).cos(), c2 * (beta + alpha).sin(), c1 * (beta - alpha).sin()];
                let rho = (ICC_INVQ[icc] as f32).max(0.05);
                let alpha = 0.5 * (2.0 * c * rho).atan2(c * c - 1.0);
                let mu = c + 1.0 / c;
                let mu = (1.0 + (4.0 * rho * rho - 4.0) / (mu * mu)).sqrt();
                let gamma = ((1.0 - mu) / (1.0 + mu)).sqrt().atan();
                let alpha = if alpha < 0.0 { (f64::from(alpha) + PI / 2.0) as f32 } else { alpha };
                let (alpha_c, alpha_s) = (f64::from(alpha.cos()), f64::from(alpha.sin()));
                let (gamma_c, gamma_s) = (f64::from(gamma.cos()), f64::from(gamma.sin()));
                mix_b[iid][icc] = [
                    (SQRT_2 * alpha_c * gamma_c) as f32,
                    (SQRT_2 * alpha_s * gamma_c) as f32,
                    (-SQRT_2 * alpha_s * gamma_s) as f32,
                    (SQRT_2 * alpha_c * gamma_s) as f32,
                ];
            }
        }
        // Phases multiples de π/4, valeurs exactes.
        let h = FRAC_1_SQRT_2 as f32;
        let cos = |p: usize| [1.0, h, 0.0, -h, -1.0, -h, 0.0, h][p];
        let sin = |p: usize| [0.0, h, 1.0, h, 0.0, -h, -1.0, -h][p];
        let smooth = std::array::from_fn(|index| {
            let (p0, p1, p2) = (index >> 6, (index >> 3) & 7, index & 7);
            let re = 0.25 * cos(p0) + 0.5 * cos(p1) + cos(p2);
            let im = 0.25 * sin(p0) + 0.5 * sin(p1) + sin(p2);
            let magnitude = 1.0 / f64::from(im).hypot(f64::from(re));
            [(f64::from(re) * magnitude) as f32, (f64::from(im) * magnitude) as f32]
        });
        let links = [0.43f32, 0.75, 0.347].map(f64::from);
        let gain = f64::from(0.39f32);
        let mut fract_allpass = [[[[0.0f32; 2]; LINKS]; 50]; 2];
        let mut phi_fract = [[[0.0f32; 2]; 50]; 2];
        for (mode, count) in ALLPASS_BANDS.iter().enumerate() {
            for k in 0..*count {
                let center = match mode {
                    0 => F_CENTER_20.get(k).map_or(f64::from(k as f32 - 6.5), |&value| f64::from(value) * 0.125),
                    _ => F_CENTER_34.get(k).map_or(f64::from(k as f32 - 26.5), |&value| f64::from(value) / 24.0),
                };
                for (m, link) in links.iter().enumerate() {
                    let theta = -PI * link * center;
                    fract_allpass[mode][k][m] = [theta.cos() as f32, theta.sin() as f32];
                }
                let theta = -PI * gain * center;
                phi_fract[mode][k] = [theta.cos() as f32, theta.sin() as f32];
            }
        }
        PsTables {
            mix_a,
            mix_b,
            smooth,
            f20_8: filters(&PROTO_20_Q8),
            f34_12: filters(&PROTO_34_Q12),
            f34_8: filters(&PROTO_34_Q8),
            f34_4: filters(&PROTO_34_Q4),
            fract_allpass,
            phi_fract,
        }
    })
}

/// Matrices de mélange par enveloppe : [0] réelles, [1] imaginaires (IPD/OPD).
type Mixing = [[[f32; PS_MAX_BANDS]; PS_MAX_ENVELOPES + 1]; 2];

pub(crate) struct PsDecoder {
    pub data: PsData,
    input: [[Complex; 44]; 5],
    delay: [[Complex; SLOTS + MAX_DELAY]; MAX_HYBRID],
    ap_delay: [[[Complex; SLOTS + MAX_AP_DELAY]; LINKS]; 50],
    peak_decay: [f32; PS_MAX_BANDS],
    power_smooth: [f32; PS_MAX_BANDS],
    peak_diff_smooth: [f32; PS_MAX_BANDS],
    h11: Mixing,
    h12: Mixing,
    h21: Mixing,
    h22: Mixing,
    opd_hist: [u8; PS_MAX_PHASE_BANDS],
    ipd_hist: [u8; PS_MAX_PHASE_BANDS],
    left: [[Complex; SLOTS]; MAX_HYBRID],
    right: [[Complex; SLOTS]; MAX_HYBRID],
    power: [[f32; SLOTS]; PS_MAX_BANDS],
    transient: [[f32; SLOTS]; PS_MAX_BANDS],
}

/// Analyse d'une sous-bande QMF en `filters.len()` sous-bandes complexes (13 prises centrées).
fn hybrid_complex(input: &[Complex], filters: &[Filter], output: &mut [[Complex; SLOTS]], slot: usize) {
    let mut re0 = [0.0f32; 6];
    let mut re1 = [0.0f32; 6];
    let mut im0 = [0.0f32; 6];
    let mut im1 = [0.0f32; 6];
    for j in 0..6 {
        re0[j] = input[j][0] + input[12 - j][0];
        re1[j] = input[j][1] - input[12 - j][1];
        im0[j] = input[j][1] + input[12 - j][1];
        im1[j] = input[j][0] - input[12 - j][0];
    }
    for (filter, band) in filters.iter().zip(output.iter_mut()) {
        let mut sum_re = filter[6][0] * input[6][0];
        let mut sum_im = filter[6][0] * input[6][1];
        for j in 0..6 {
            sum_re += filter[j][0] * re0[j] - filter[j][1] * re1[j];
            sum_im += filter[j][0] * im0[j] + filter[j][1] * im1[j];
        }
        band[slot] = [sum_re, sum_im];
    }
}

impl PsDecoder {
    pub(crate) fn new() -> Box<Self> {
        Box::new(Self {
            data: PsData::default(),
            input: [[[0.0; 2]; 44]; 5],
            delay: [[[0.0; 2]; SLOTS + MAX_DELAY]; MAX_HYBRID],
            ap_delay: [[[[0.0; 2]; SLOTS + MAX_AP_DELAY]; LINKS]; 50],
            peak_decay: [0.0; PS_MAX_BANDS],
            power_smooth: [0.0; PS_MAX_BANDS],
            peak_diff_smooth: [0.0; PS_MAX_BANDS],
            h11: [[[0.0; PS_MAX_BANDS]; PS_MAX_ENVELOPES + 1]; 2],
            h12: [[[0.0; PS_MAX_BANDS]; PS_MAX_ENVELOPES + 1]; 2],
            h21: [[[0.0; PS_MAX_BANDS]; PS_MAX_ENVELOPES + 1]; 2],
            h22: [[[0.0; PS_MAX_BANDS]; PS_MAX_ENVELOPES + 1]; 2],
            opd_hist: [0; PS_MAX_PHASE_BANDS],
            ipd_hist: [0; PS_MAX_PHASE_BANDS],
            left: [[[0.0; 2]; SLOTS]; MAX_HYBRID],
            right: [[[0.0; 2]; SLOTS]; MAX_HYBRID],
            power: [[0.0; SLOTS]; PS_MAX_BANDS],
            transient: [[0.0; SLOTS]; PS_MAX_BANDS],
        })
    }

    /// État d'un décodeur neuf, sans allocation ni grande copie sur la pile.
    pub(crate) fn restart(&mut self) {
        self.data = PsData::default();
        for row in &mut self.input {
            row.fill([0.0; 2]);
        }
        for row in &mut self.delay {
            row.fill([0.0; 2]);
        }
        for link in self.ap_delay.iter_mut().flatten() {
            link.fill([0.0; 2]);
        }
        self.peak_decay.fill(0.0);
        self.power_smooth.fill(0.0);
        self.peak_diff_smooth.fill(0.0);
        for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
            for row in h.iter_mut().flatten() {
                row.fill(0.0);
            }
        }
        self.opd_hist.fill(0);
        self.ipd_hist.fill(0);
    }

    /// Stéréo reconstruite : `left` (mono en entrée) et `right`, signaux QMF ; `top` est la
    /// première bande QMF au-dessus du SBR (kx + M).
    pub(crate) fn apply(&mut self, left: &mut [[Complex; 64]; X_SLOTS], right: &mut [[Complex; 64]; X_SLOTS], top: usize) {
        let is34 = usize::from(self.data.is34bands);
        let top = (top + HYBRID_BANDS[is34]).saturating_sub(64).min(HYBRID_BANDS[is34]);
        for band in &mut self.delay[top..HYBRID_BANDS[is34]] {
            band.fill([0.0; 2]);
        }
        if top < ALLPASS_BANDS[is34] {
            for link in self.ap_delay[top..ALLPASS_BANDS[is34]].iter_mut().flatten() {
                link.fill([0.0; 2]);
            }
        }
        self.hybrid_analysis(left, is34 == 1);
        self.decorrelate(is34 == 1);
        self.stereo_processing(is34 == 1);
        hybrid_synthesis(left, &self.left, is34 == 1);
        hybrid_synthesis(right, &self.right, is34 == 1);
    }

    fn hybrid_analysis(&mut self, x: &[[Complex; 64]; X_SLOTS], is34: bool) {
        let tables = tables();
        for (i, input) in self.input.iter_mut().enumerate() {
            for j in 0..X_SLOTS {
                input[j + 6] = x[j][i];
            }
        }
        let out = &mut self.left;
        for slot in 0..SLOTS {
            if is34 {
                hybrid_complex(&self.input[0][slot..], &tables.f34_12, &mut out[0..12], slot);
                hybrid_complex(&self.input[1][slot..], &tables.f34_8, &mut out[12..20], slot);
                hybrid_complex(&self.input[2][slot..], &tables.f34_4, &mut out[20..24], slot);
                hybrid_complex(&self.input[3][slot..], &tables.f34_4, &mut out[24..28], slot);
                hybrid_complex(&self.input[4][slot..], &tables.f34_4, &mut out[28..32], slot);
            } else {
                let mut temp = [[[0.0f32; 2]; SLOTS]; 8];
                hybrid_complex(&self.input[0][slot..], &tables.f20_8, &mut temp, slot);
                let t = |q: usize| temp[q][slot];
                out[0][slot] = t(6);
                out[1][slot] = t(7);
                out[2][slot] = t(0);
                out[3][slot] = t(1);
                out[4][slot] = [t(2)[0] + t(5)[0], t(2)[1] + t(5)[1]];
                out[5][slot] = [t(3)[0] + t(4)[0], t(3)[1] + t(4)[1]];
                for (band, reverse) in [(1usize, true), (2, false)] {
                    let input = &self.input[band][slot..];
                    let g = &PROTO_20_Q2;
                    let re_in = g[6] * input[6][0];
                    let im_in = g[6] * input[6][1];
                    let (mut re_op, mut im_op) = (0.0f32, 0.0f32);
                    for j in (0..6).step_by(2) {
                        re_op += g[j + 1] * (input[j + 1][0] + input[12 - j - 1][0]);
                        im_op += g[j + 1] * (input[j + 1][1] + input[12 - j - 1][1]);
                    }
                    let base = 6 + 2 * (band - 1);
                    let (sum, difference) = ([re_in + re_op, im_in + im_op], [re_in - re_op, im_in - im_op]);
                    out[base + usize::from(reverse)][slot] = sum;
                    out[base + usize::from(!reverse)][slot] = difference;
                }
            }
        }
        let (offset, first) = if is34 { (27, 5) } else { (7, 3) };
        for i in first..64 {
            for j in 0..SLOTS {
                out[offset + i][j] = x[j][i];
            }
        }
        for input in &mut self.input {
            input.copy_within(32..38, 0);
        }
    }

    fn decorrelate(&mut self, is34: bool) {
        const PEAK_DECAY: f32 = 0.765_928_35;
        const TRANSIENT_IMPACT: f32 = 1.5;
        const A_SMOOTH: f32 = 0.25;
        const DECAY_SLOPE: f32 = 0.05;
        const ALLPASS: [f32; LINKS] = [0.651_439_05, 0.564_718_1, 0.489_541_66];
        let tables = tables();
        let mode = usize::from(is34);
        let k_to_i: &[u8] = if is34 { &K_TO_I_34 } else { &K_TO_I_20 };
        for row in &mut self.power {
            row.fill(0.0);
        }
        if self.data.is34bands_old != is34 {
            self.peak_decay.fill(0.0);
            self.power_smooth.fill(0.0);
            self.peak_diff_smooth.fill(0.0);
            for row in &mut self.delay {
                row.fill([0.0; 2]);
            }
            for link in self.ap_delay.iter_mut().flatten() {
                link.fill([0.0; 2]);
            }
        }
        for k in 0..HYBRID_BANDS[mode] {
            let power = &mut self.power[usize::from(k_to_i[k])];
            for (target, value) in power.iter_mut().zip(&self.left[k]) {
                *target += value[0] * value[0] + value[1] * value[1];
            }
        }
        for i in 0..PAR_BANDS[mode] {
            for n in 0..SLOTS {
                let power = self.power[i][n];
                let decayed = PEAK_DECAY * self.peak_decay[i];
                self.peak_decay[i] = decayed.max(power);
                self.power_smooth[i] += A_SMOOTH * (power - self.power_smooth[i]);
                self.peak_diff_smooth[i] += A_SMOOTH * (self.peak_decay[i] - power - self.peak_diff_smooth[i]);
                let denominator = TRANSIENT_IMPACT * self.peak_diff_smooth[i];
                self.transient[i][n] = if denominator > self.power_smooth[i] { self.power_smooth[i] / denominator } else { 1.0 };
            }
        }
        for k in 0..HYBRID_BANDS[mode] {
            let delay = &mut self.delay[k];
            delay.copy_within(SLOTS..SLOTS + MAX_DELAY, 0);
            delay[MAX_DELAY..].copy_from_slice(&self.left[k]);
            let gain = &self.transient[usize::from(k_to_i[k])];
            let out = &mut self.right[k];
            if k < ALLPASS_BANDS[mode] {
                let slope = (1.0 - DECAY_SLOPE * (k as i32 - DECAY_CUTOFF[mode]) as f32).clamp(0.0, 1.0);
                let ag: [f32; LINKS] = std::array::from_fn(|m| ALLPASS[m] * slope);
                let phi = tables.phi_fract[mode][k];
                let fract = &tables.fract_allpass[mode][k];
                let ap = &mut self.ap_delay[k];
                for link in ap.iter_mut() {
                    link.copy_within(SLOTS..SLOTS + MAX_AP_DELAY, 0);
                }
                for n in 0..SLOTS {
                    let input = delay[n + MAX_DELAY - 2];
                    let mut re = input[0] * phi[0] - input[1] * phi[1];
                    let mut im = input[0] * phi[1] + input[1] * phi[0];
                    for m in 0..LINKS {
                        let (a_re, a_im) = (ag[m] * re, ag[m] * im);
                        let link = ap[m][n + 2 - m];
                        let (apd_re, apd_im) = (re, im);
                        re = link[0] * fract[m][0] - link[1] * fract[m][1];
                        re -= a_re;
                        im = link[0] * fract[m][1] + link[1] * fract[m][0];
                        im -= a_im;
                        ap[m][n + 5] = [apd_re + ag[m] * re, apd_im + ag[m] * im];
                    }
                    out[n] = [gain[n] * re, gain[n] * im];
                }
            } else {
                let lag = if k < SHORT_DELAY_BAND[mode] { 14 } else { 1 };
                for n in 0..SLOTS {
                    let value = delay[n + MAX_DELAY - lag];
                    out[n] = [value[0] * gain[n], value[1] * gain[n]];
                }
            }
        }
    }

    fn stereo_processing(&mut self, is34: bool) {
        let tables = tables();
        let mode = usize::from(is34);
        let data = &self.data;
        let k_to_i: &[u8] = if is34 { &K_TO_I_34 } else { &K_TO_I_20 };
        let mix = if data.icc_mode < 3 { &tables.mix_a } else { &tables.mix_b };
        let old = data.num_env_old;
        if old != 0 && old <= PS_MAX_ENVELOPES {
            for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                h[0][0] = h[0][old];
                h[1][0] = h[1][old];
            }
        }
        let num_env = data.num_env.min(PS_MAX_ENVELOPES);
        let mut iid = [[0i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
        let mut icc = [[0i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
        let mut ipd = [[0i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
        let mut opd = [[0i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
        for e in 0..num_env {
            remap(&mut iid[e], &data.iid_par[e], data.nr_iid_par, is34, true);
            remap(&mut icc[e], &data.icc_par[e], data.nr_icc_par, is34, true);
            if data.enable_ipdopd {
                remap(&mut ipd[e], &data.ipd_par[e], data.nr_ipdopd_par, is34, false);
                remap(&mut opd[e], &data.opd_par[e], data.nr_ipdopd_par, is34, false);
            }
        }
        if is34 != data.is34bands_old {
            for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                for part in h.iter_mut() {
                    if is34 {
                        map_values_20_to_34(&mut part[0]);
                    } else {
                        map_values_34_to_20(&mut part[0]);
                    }
                }
            }
            self.ipd_hist.fill(0);
            self.opd_hist.fill(0);
        }
        let quant_offset = 7 + 23 * usize::from(data.iid_quant);
        for e in 0..num_env {
            for b in 0..PAR_BANDS[mode] {
                let row = (i32::from(iid[e][b]) + quant_offset as i32).clamp(0, 45) as usize;
                let [mut h11, mut h12, mut h21, mut h22] = mix[row][usize::from(icc[e][b] as u8 & 7)];
                if data.enable_ipdopd && b < PHASE_BANDS[mode] {
                    let opd_index = usize::from(self.opd_hist[b]) * 8 + (opd[e][b] as u8 & 7) as usize;
                    let ipd_index = usize::from(self.ipd_hist[b]) * 8 + (ipd[e][b] as u8 & 7) as usize;
                    let [opd_re, opd_im] = tables.smooth[opd_index];
                    let [ipd_re, ipd_im] = tables.smooth[ipd_index];
                    self.opd_hist[b] = (opd_index & 0x3F) as u8;
                    self.ipd_hist[b] = (ipd_index & 0x3F) as u8;
                    let adjust_re = opd_re * ipd_re + opd_im * ipd_im;
                    let adjust_im = opd_im * ipd_re - opd_re * ipd_im;
                    let (h11i, h21i) = (h11 * opd_im, h21 * opd_im);
                    let (h12i, h22i) = (h12 * adjust_im, h22 * adjust_im);
                    h11 *= opd_re;
                    h12 *= adjust_re;
                    h21 *= opd_re;
                    h22 *= adjust_re;
                    self.h11[1][e + 1][b] = h11i;
                    self.h12[1][e + 1][b] = h12i;
                    self.h21[1][e + 1][b] = h21i;
                    self.h22[1][e + 1][b] = h22i;
                }
                self.h11[0][e + 1][b] = h11;
                self.h12[0][e + 1][b] = h12;
                self.h21[0][e + 1][b] = h21;
                self.h22[0][e + 1][b] = h22;
            }
            let start = data.border_position[e];
            let stop = data.border_position[e + 1];
            let length = stop - start;
            let width = 1.0 / if length != 0 { length as f32 } else { 1.0 };
            for k in 0..HYBRID_BANDS[mode] {
                let b = usize::from(k_to_i[k]);
                let mut h = [[self.h11[0][e][b], self.h12[0][e][b], self.h21[0][e][b], self.h22[0][e][b]], [0.0; 4]];
                let next = [
                    [self.h11[0][e + 1][b], self.h12[0][e + 1][b], self.h21[0][e + 1][b], self.h22[0][e + 1][b]],
                    [self.h11[1][e + 1][b], self.h12[1][e + 1][b], self.h21[1][e + 1][b], self.h22[1][e + 1][b]],
                ];
                if data.enable_ipdopd {
                    let imaginary = [self.h11[1][e][b], self.h12[1][e][b], self.h21[1][e][b], self.h22[1][e][b]];
                    let negate = (is34 && (9..=13).contains(&k)) || (!is34 && k <= 1);
                    h[1] = if negate { imaginary.map(|value| -value) } else { imaginary };
                }
                let mut step = [[0.0f32; 4]; 2];
                for part in 0..2 {
                    for i in 0..4 {
                        step[part][i] = (next[part][i] - h[part][i]) * width;
                    }
                }
                if length <= 0 {
                    continue;
                }
                let first = (start + 1).clamp(0, SLOTS as i32) as usize;
                let last = (stop + 1).clamp(0, SLOTS as i32) as usize;
                let (l, r) = (&mut self.left[k], &mut self.right[k]);
                for n in first..last {
                    let (l_re, l_im, r_re, r_im) = (l[n][0], l[n][1], r[n][0], r[n][1]);
                    for i in 0..4 {
                        h[0][i] += step[0][i];
                    }
                    if data.enable_ipdopd {
                        for i in 0..4 {
                            h[1][i] += step[1][i];
                        }
                        let (a, c) = (h[0], h[1]);
                        l[n] = [
                            a[0] * l_re + a[2] * r_re - c[0] * l_im - c[2] * r_im,
                            a[0] * l_im + a[2] * r_im + c[0] * l_re + c[2] * r_re,
                        ];
                        r[n] = [
                            a[1] * l_re + a[3] * r_re - c[1] * l_im - c[3] * r_im,
                            a[1] * l_im + a[3] * r_im + c[1] * l_re + c[3] * r_re,
                        ];
                    } else {
                        let a = h[0];
                        l[n] = [a[0] * l_re + a[2] * r_re, a[0] * l_im + a[2] * r_im];
                        r[n] = [a[1] * l_re + a[3] * r_re, a[1] * l_im + a[3] * r_im];
                    }
                }
            }
        }
    }
}

/// Synthèse hybride : somme des sous-bandes de chaque bande QMF basse, recopie des autres.
fn hybrid_synthesis(x: &mut [[Complex; 64]; X_SLOTS], bands: &[[Complex; SLOTS]; MAX_HYBRID], is34: bool) {
    let groups: &[(usize, usize)] = if is34 {
        &[(0, 12), (12, 20), (20, 24), (24, 28), (28, 32)]
    } else {
        &[(0, 6), (6, 8), (8, 10)]
    };
    for n in 0..SLOTS {
        for (qmf, &(from, to)) in groups.iter().enumerate() {
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for band in &bands[from..to] {
                re += band[n][0];
                im += band[n][1];
            }
            x[n][qmf] = [re, im];
        }
    }
    let (offset, first) = if is34 { (27, 5) } else { (7, 3) };
    for i in first..64 {
        for n in 0..SLOTS {
            x[n][i] = bands[offset + i][n];
        }
    }
}

/// Indices de paramètres ramenés au nombre de bandes du banc (tableaux 8.46 et 8.47).
fn remap(target: &mut [i8; PS_MAX_BANDS], source: &[i8; PS_MAX_BANDS], count: usize, is34: bool, full: bool) {
    let p = |i: usize| i32::from(source[i]);
    let set = |target: &mut [i8; PS_MAX_BANDS], i: usize, value: i32| target[i] = value as i8;
    if is34 {
        match count {
            20 | 11 => {
                if full {
                    for (i, j) in [(33, 19), (32, 19), (31, 18), (30, 18), (29, 18), (28, 18), (27, 17), (26, 17), (25, 16), (24, 16), (23, 15), (22, 15), (21, 14), (20, 14), (19, 13), (18, 12), (17, 11)] {
                        set(target, i, p(j));
                    }
                }
                for (i, j) in [(16, 10), (15, 9), (14, 9), (13, 8), (12, 8), (11, 7), (10, 6), (9, 5), (8, 5), (7, 4), (6, 4), (5, 3), (3, 2), (2, 1), (0, 0)] {
                    set(target, i, p(j));
                }
                set(target, 4, (p(2) + p(3)) / 2);
                set(target, 1, (p(0) + p(1)) / 2);
            }
            10 | 5 => {
                if full {
                    for (i, j) in [(33, 9), (32, 9), (31, 9), (30, 9), (29, 9), (28, 9), (27, 8), (26, 8), (25, 8), (24, 8), (23, 7), (22, 7), (21, 7), (20, 7), (19, 6), (18, 6), (17, 5), (16, 5)] {
                        set(target, i, p(j));
                    }
                } else {
                    target[16] = 0;
                }
                for (i, j) in [(15, 4), (14, 4), (13, 4), (12, 4), (11, 3), (10, 3), (9, 2), (8, 2), (7, 2), (6, 2), (5, 1), (4, 1), (3, 1), (2, 0), (1, 0), (0, 0)] {
                    set(target, i, p(j));
                }
            }
            _ => *target = *source,
        }
    } else {
        match count {
            34 | 17 => {
                set(target, 0, (2 * p(0) + p(1)) / 3);
                set(target, 1, (p(1) + 2 * p(2)) / 3);
                set(target, 2, (2 * p(3) + p(4)) / 3);
                set(target, 3, (p(4) + 2 * p(5)) / 3);
                set(target, 4, (p(6) + p(7)) / 2);
                set(target, 5, (p(8) + p(9)) / 2);
                set(target, 6, p(10));
                set(target, 7, p(11));
                set(target, 8, (p(12) + p(13)) / 2);
                set(target, 9, (p(14) + p(15)) / 2);
                set(target, 10, p(16));
                if full {
                    set(target, 11, p(17));
                    set(target, 12, p(18));
                    set(target, 13, p(19));
                    set(target, 14, (p(20) + p(21)) / 2);
                    set(target, 15, (p(22) + p(23)) / 2);
                    set(target, 16, (p(24) + p(25)) / 2);
                    set(target, 17, (p(26) + p(27)) / 2);
                    set(target, 18, (p(28) + p(29) + p(30) + p(31)) / 4);
                    set(target, 19, (p(32) + p(33)) / 2);
                }
            }
            10 | 5 => {
                let last = if full { 9 } else {
                    target[10] = 0;
                    4
                };
                for b in (0..=last).rev() {
                    target[2 * b + 1] = source[b];
                    target[2 * b] = source[b];
                }
            }
            _ => *target = *source,
        }
    }
}

/// Matrices de la dernière enveloppe ramenées de 20 à 34 bandes.
fn map_values_20_to_34(par: &mut [f32; PS_MAX_BANDS]) {
    let p = *par;
    let half = |a: f32, b: f32| (a + b) * 0.5;
    for (i, j) in [(33, 19), (32, 19), (31, 18), (30, 18), (29, 18), (28, 18), (27, 17), (26, 17), (25, 16), (24, 16), (23, 15), (22, 15), (21, 14), (20, 14), (19, 13), (18, 12), (17, 11), (16, 10), (15, 9), (14, 9), (13, 8), (12, 8), (11, 7), (10, 6), (9, 5), (8, 5), (7, 4), (6, 4), (5, 3)] {
        par[i] = p[j];
    }
    par[4] = half(p[2], p[3]);
    par[3] = p[2];
    par[2] = p[1];
    par[1] = half(p[0], p[1]);
}

/// Matrices de la dernière enveloppe ramenées de 34 à 20 bandes.
fn map_values_34_to_20(par: &mut [f32; PS_MAX_BANDS]) {
    let p = *par;
    let half = |a: f32, b: f32| (a + b) * 0.5;
    par[0] = (2.0 * p[0] + p[1]) * 0.333_333_33;
    par[1] = (p[1] + 2.0 * p[2]) * 0.333_333_33;
    par[2] = (2.0 * p[3] + p[4]) * 0.333_333_33;
    par[3] = (p[4] + 2.0 * p[5]) * 0.333_333_33;
    par[4] = half(p[6], p[7]);
    par[5] = half(p[8], p[9]);
    par[6] = p[10];
    par[7] = p[11];
    par[8] = half(p[12], p[13]);
    par[9] = half(p[14], p[15]);
    par[10] = p[16];
    par[11] = p[17];
    par[12] = p[18];
    par[13] = p[19];
    par[14] = half(p[20], p[21]);
    par[15] = half(p[22], p[23]);
    par[16] = half(p[24], p[25]);
    par[17] = half(p[26], p[27]);
    par[18] = (p[28] + p[29] + p[30] + p[31]) * 0.25;
    par[19] = half(p[32], p[33]);
}

#[cfg(test)]
#[path = "aac_ps_tests.rs"]
mod tests;
