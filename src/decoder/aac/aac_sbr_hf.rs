//! Reconstruction de la bande haute SBR (ISO/IEC 14496-3, 4.6.18.5 à 4.6.18.7) : bande basse
//! QMF, prédiction linéaire et génération HF par patchs, puis ajustement d'enveloppe
//! (correspondance des paramètres, estimation d'énergie, gains limités, lissage, bruit et
//! sinusoïdes) et assemblage du signal QMF à synthétiser.
//!
//! L'ordre des opérations flottantes suit la référence flottante (FFmpeg) pour un résultat
//! équivalent à la précision du flottant simple.

use super::aac_qmf::Complex;
use super::aac_sbr_data::{MAX_BANDS, MAX_ENVELOPES, SbrChannelData};
use super::aac_sbr_freq::FrequencyTables;
use super::aac_sbr_tables::NOISE_TABLE;

/// Retard de l'ajustement d'enveloppe (t_HFAdj) et de la génération HF (t_HFGen), en intervalles.
pub(crate) const T_HF_ADJ: usize = 2;
pub(crate) const T_HF_GEN: usize = 8;
/// Intervalles de la bande basse : 8 de la trame précédente et 32 au plus de la courante.
pub(crate) const LOW_SLOTS: usize = 40;
/// Intervalles du signal QMF reconstruit : 32 au plus plus l'anticipation du PS.
pub(crate) const X_SLOTS: usize = 38;
/// Historique des gains lissés : 2 × 19 bornes + 4 intervalles de lissage.
const TEMP_SLOTS: usize = 42;

/// Tampons de travail de la génération HF, partagés par les canaux d'un élément.
pub(crate) struct HfWork {
    pub x_low: [[Complex; LOW_SLOTS]; 32],
    pub x_high: [[Complex; LOW_SLOTS]; 64],
    alpha0: [Complex; 32],
    alpha1: [Complex; 32],
    e_orig: [[f32; MAX_BANDS]; MAX_ENVELOPES],
    q_mapped: [[f32; MAX_BANDS]; MAX_ENVELOPES],
    s_mapped: [[bool; MAX_BANDS]; MAX_ENVELOPES],
    e_curr: [[f32; MAX_BANDS]; MAX_ENVELOPES],
    q_m: [[f32; MAX_BANDS]; MAX_ENVELOPES],
    s_m: [[f32; MAX_BANDS]; MAX_ENVELOPES],
    gain: [[f32; MAX_BANDS]; MAX_ENVELOPES],
}

impl HfWork {
    pub(crate) fn new() -> Box<Self> {
        Box::new(Self {
            x_low: [[[0.0; 2]; LOW_SLOTS]; 32],
            x_high: [[[0.0; 2]; LOW_SLOTS]; 64],
            alpha0: [[0.0; 2]; 32],
            alpha1: [[0.0; 2]; 32],
            e_orig: [[0.0; MAX_BANDS]; MAX_ENVELOPES],
            q_mapped: [[0.0; MAX_BANDS]; MAX_ENVELOPES],
            s_mapped: [[false; MAX_BANDS]; MAX_ENVELOPES],
            e_curr: [[0.0; MAX_BANDS]; MAX_ENVELOPES],
            q_m: [[0.0; MAX_BANDS]; MAX_ENVELOPES],
            s_m: [[0.0; MAX_BANDS]; MAX_ENVELOPES],
            gain: [[0.0; MAX_BANDS]; MAX_ENVELOPES],
        })
    }
}

/// État de l'ajustement d'enveloppe propre à un canal.
pub(crate) struct HfState {
    /// Facteurs de largeur de bande (chirp) par bande de bruit.
    pub bw: [f32; 5],
    g_temp: [[f32; MAX_BANDS]; TEMP_SLOTS],
    q_temp: [[f32; MAX_BANDS]; TEMP_SLOTS],
    pub noise_index: usize,
    sine_index: usize,
    /// Sinusoïdes par bande : [0] dernière enveloppe de la trame précédente.
    s_index_mapped: [[u8; MAX_BANDS]; 8],
    /// Énergies et planchers de bruit déquantifiés ([0] inutilisé).
    pub env: [[f32; MAX_BANDS]; MAX_ENVELOPES + 1],
    pub noise: [[f32; 5]; 3],
}

impl HfState {
    pub(crate) fn new() -> Self {
        Self {
            bw: [0.0; 5],
            g_temp: [[0.0; MAX_BANDS]; TEMP_SLOTS],
            q_temp: [[0.0; MAX_BANDS]; TEMP_SLOTS],
            noise_index: 0,
            sine_index: 0,
            s_index_mapped: [[0; MAX_BANDS]; 8],
            env: [[0.0; MAX_BANDS]; MAX_ENVELOPES + 1],
            noise: [[0.0; 5]; 3],
        }
    }
}

impl HfState {
    /// État initial, en place.
    pub(crate) fn clear(&mut self) {
        self.bw.fill(0.0);
        for row in self.g_temp.iter_mut().chain(self.q_temp.iter_mut()) {
            row.fill(0.0);
        }
        self.noise_index = 0;
        self.sine_index = 0;
        for row in &mut self.s_index_mapped {
            row.fill(0);
        }
        for row in &mut self.env {
            row.fill(0.0);
        }
        for row in &mut self.noise {
            row.fill(0.0);
        }
    }
}

/// Paramètres d'en-tête utiles à l'ajustement.
pub(crate) struct AdjustParams<'a> {
    pub tables: &'a FrequencyTables,
    pub limiter_gains: u8,
    pub interpol_freq: bool,
    pub smoothing_mode: bool,
    pub reset: bool,
}

/// Bande basse X_low (4.6.18.5) : `kx` = [précédent, courant].
pub(crate) fn low_band(
    x_low: &mut [[Complex; LOW_SLOTS]; 32],
    current: &[[Complex; 32]; 32],
    previous: &[[Complex; 32]; 32],
    kx: [usize; 2],
    slots: usize,
) {
    for band in x_low.iter_mut() {
        band.fill([0.0; 2]);
    }
    for (k, band) in x_low.iter_mut().enumerate().take(kx[1].min(32)) {
        for i in T_HF_GEN..slots + T_HF_GEN {
            band[i] = current[i - T_HF_GEN][k];
        }
    }
    for (k, band) in x_low.iter_mut().enumerate().take(kx[0].min(32)) {
        for i in 0..T_HF_GEN {
            band[i] = previous[i + slots - T_HF_GEN][k];
        }
    }
}

/// Prédiction linéaire d'ordre 2 par covariance (4.6.18.6.2) des `k0` premières bandes.
pub(crate) fn inverse_filter(work: &mut HfWork, k0: usize) {
    for k in 0..k0.min(32) {
        let x = &work.x_low[k];
        let correlate = |lag: usize| -> (f32, f32) {
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for i in 1..38 {
                re += x[i][0] * x[i + lag][0] + x[i][1] * x[i + lag][1];
                im += x[i][0] * x[i + lag][1] - x[i][1] * x[i + lag][0];
            }
            (re, im)
        };
        let mut energy = 0.0f32;
        for value in &x[1..38] {
            energy += value[0] * value[0] + value[1] * value[1];
        }
        let phi22 = energy + x[0][0] * x[0][0] + x[0][1] * x[0][1];
        let phi11 = energy + x[38][0] * x[38][0] + x[38][1] * x[38][1];
        let (re1, im1) = correlate(1);
        let phi12 = [re1 + x[0][0] * x[1][0] + x[0][1] * x[1][1], im1 + x[0][0] * x[1][1] - x[0][1] * x[1][0]];
        let phi01 = [re1 + x[38][0] * x[39][0] + x[38][1] * x[39][1], im1 + x[38][0] * x[39][1] - x[38][1] * x[39][0]];
        let (re2, im2) = correlate(2);
        let phi02 = [re2 + x[0][0] * x[2][0] + x[0][1] * x[2][1], im2 + x[0][0] * x[2][1] - x[0][1] * x[2][0]];

        let det = phi22 * phi11 - (phi12[0] * phi12[0] + phi12[1] * phi12[1]) / 1.000_001_f32;
        let mut alpha1 = [0.0f32; 2];
        if det != 0.0 {
            let re = phi01[0] * phi12[0] - phi01[1] * phi12[1] - phi02[0] * phi11;
            let im = phi01[0] * phi12[1] + phi01[1] * phi12[0] - phi02[1] * phi11;
            alpha1 = [re / det, im / det];
        }
        let mut alpha0 = [0.0f32; 2];
        if phi11 != 0.0 {
            let re = phi01[0] + alpha1[0] * phi12[0] + alpha1[1] * phi12[1];
            let im = phi01[1] + alpha1[1] * phi12[0] - alpha1[0] * phi12[1];
            alpha0 = [-re / phi11, -im / phi11];
        }
        if alpha1[0] * alpha1[0] + alpha1[1] * alpha1[1] >= 16.0 || alpha0[0] * alpha0[0] + alpha0[1] * alpha0[1] >= 16.0 {
            alpha0 = [0.0; 2];
            alpha1 = [0.0; 2];
        }
        work.alpha0[k] = alpha0;
        work.alpha1[k] = alpha1;
    }
}

/// Facteurs de largeur de bande selon les modes de filtrage inverse (4.6.18.6.2).
pub(crate) fn chirp(state: &mut HfState, data: &SbrChannelData, n_q: usize) {
    const TARGET: [f32; 4] = [0.0, 0.75, 0.9, 0.98];
    for i in 0..n_q {
        let (current, previous) = (data.invf[0][i], data.invf[1][i]);
        let mut bw = if current + previous == 1 { 0.6 } else { TARGET[usize::from(current & 3)] };
        bw = if bw < state.bw[i] {
            0.75 * bw + 0.25 * state.bw[i]
        } else {
            0.906_25 * bw + 0.093_75 * state.bw[i]
        };
        state.bw[i] = if bw < 0.015_625 { 0.0 } else { bw };
    }
}

/// Génération HF (4.6.18.6.3) : chaque patch recopie des sous-bandes basses filtrées.
pub(crate) fn generate(work: &mut HfWork, state: &HfState, data: &SbrChannelData, tables: &FrequencyTables) {
    let start = 2 * usize::from(data.t_env[0]);
    let end = (2 * usize::from(data.t_env[data.num_env])).min(LOW_SLOTS - T_HF_ADJ);
    let mut k = tables.kx;
    let mut g = 0usize;
    for patch in 0..tables.patches {
        for x in 0..usize::from(tables.patch_bands[patch]) {
            let p = usize::from(tables.patch_start[patch]) + x;
            while g <= tables.n_q && k >= usize::from(tables.noise[g]) {
                g += 1;
            }
            if g == 0 || k >= 64 || p >= 32 {
                // Aucune bande de bruit : génération interrompue, comme la référence.
                return;
            }
            g -= 1;
            let bw = state.bw[g.min(4)];
            let (a0, a1) = (work.alpha0[p], work.alpha1[p]);
            let alpha = [a1[0] * bw * bw, a1[1] * bw * bw, a0[0] * bw, a0[1] * bw];
            let low = work.x_low[p];
            let high = &mut work.x_high[k];
            for i in start + T_HF_ADJ..end + T_HF_ADJ {
                let (l2, l1, l0) = (low[i - 2], low[i - 1], low[i]);
                high[i] = [
                    l2[0] * alpha[0] - l2[1] * alpha[1] + l1[0] * alpha[2] - l1[1] * alpha[3] + l0[0],
                    l2[1] * alpha[0] + l2[0] * alpha[1] + l1[1] * alpha[2] + l1[0] * alpha[3] + l0[1],
                ];
            }
            k += 1;
        }
    }
    for band in work.x_high.iter_mut().take((tables.kx + tables.m).min(64)).skip(k) {
        band.fill([0.0; 2]);
    }
}

/// Correspondance des paramètres sur les sous-bandes QMF (4.6.18.7.2). `Err` si les tables
/// ne correspondent plus à kx (le SBR est alors coupé).
pub(crate) fn map_parameters(work: &mut HfWork, state: &mut HfState, data: &SbrChannelData, tables: &FrequencyTables) -> Result<(), ()> {
    let kx = tables.kx;
    for row in &mut state.s_index_mapped[1..] {
        row.fill(0);
    }
    for e in 0..data.num_env {
        let resolution = usize::from(data.freq_res[e + 1]);
        let table = tables.bands(resolution);
        if usize::from(table[0]) != kx {
            return Err(());
        }
        for i in 0..table.len() - 1 {
            for m in usize::from(table[i])..usize::from(table[i + 1]) {
                work.e_orig[e][m - kx] = state.env[e + 1][i];
            }
        }
        let floor = usize::from(data.num_noise > 1 && data.t_env[e] >= data.t_q[1]);
        for i in 0..tables.n_q {
            for m in usize::from(tables.noise[i])..usize::from(tables.noise[i + 1]) {
                work.q_mapped[e][m - kx] = state.noise[floor + 1][i];
            }
        }
        if data.add_harmonic_flag {
            for i in 0..tables.n[1] {
                let middle = (usize::from(tables.high[i]) + usize::from(tables.high[i + 1])) >> 1;
                let previous = state.s_index_mapped[0][middle - kx] == 1;
                state.s_index_mapped[e + 1][middle - kx] = u8::from(data.add_harmonic[i] && (e as i32 >= data.e_a[1] || previous));
            }
        }
        for i in 0..table.len() - 1 {
            let range = usize::from(table[i]) - kx..usize::from(table[i + 1]) - kx;
            let present = state.s_index_mapped[e + 1][range.clone()].iter().any(|&flag| flag != 0);
            work.s_mapped[e][range].fill(present);
        }
    }
    state.s_index_mapped[0] = state.s_index_mapped[data.num_env];
    Ok(())
}

fn sum_squares(values: &[Complex]) -> f32 {
    let mut sum = 0.0f32;
    for value in values {
        sum += value[0] * value[0] + value[1] * value[1];
    }
    sum
}

/// Énergie courante de la bande haute par enveloppe (4.6.18.7.3).
pub(crate) fn estimate_envelope(work: &mut HfWork, data: &SbrChannelData, params: &AdjustParams<'_>) {
    let tables = params.tables;
    let kx = tables.kx;
    for e in 0..data.num_env {
        let (from, to) = (usize::from(data.t_env[e]), usize::from(data.t_env[e + 1]));
        let (low, high) = (2 * from + T_HF_ADJ, 2 * to + T_HF_ADJ);
        if low >= LOW_SLOTS {
            return;
        }
        let high = high.min(LOW_SLOTS);
        if params.interpol_freq {
            let reciprocal = 0.5 / (to - from) as f32;
            for m in 0..tables.m {
                work.e_curr[e][m] = sum_squares(&work.x_high[m + kx][low..high]) * reciprocal;
            }
        } else {
            let size = 2 * (to - from);
            let table = tables.bands(usize::from(data.freq_res[e + 1]));
            for p in 0..table.len() - 1 {
                let (first, last) = (usize::from(table[p]), usize::from(table[p + 1]));
                let mut sum = 0.0f32;
                for k in first..last {
                    sum += sum_squares(&work.x_high[k][low..high]);
                }
                sum /= (size * (last - first)) as f32;
                work.e_curr[e][first - kx..last - kx].fill(sum);
            }
        }
    }
}

/// Gains d'enveloppe, de bruit et de sinusoïde, limités puis compensés (4.6.18.7.4).
pub(crate) fn compute_gains(work: &mut HfWork, data: &SbrChannelData, state: &HfState, params: &AdjustParams<'_>) {
    // Gains maximaux du limiteur : -3 dB, 0 dB, +3 dB, sans limite.
    const LIMITS: [f32; 4] = [0.70795, 1.0, 1.41254, 10_000_000_000.0];
    let tables = params.tables;
    let kx = tables.kx;
    for e in 0..data.num_env {
        let delta = !(e as i32 == data.e_a[1] || e as i32 == data.e_a[0]);
        for k in 0..tables.n_lim {
            let range = usize::from(tables.limiter[k]) - kx..usize::from(tables.limiter[k + 1]) - kx;
            for m in range.clone() {
                let e_orig = work.e_orig[e][m];
                let q_mapped = work.q_mapped[e][m];
                let temp = e_orig / (1.0 + q_mapped);
                work.q_m[e][m] = (temp * q_mapped).sqrt();
                work.s_m[e][m] = (temp * f32::from(state.s_index_mapped[e + 1][m])).sqrt();
                let gain = if !work.s_mapped[e][m] {
                    let noise = if delta { q_mapped } else { 0.0 };
                    (e_orig / ((1.0 + work.e_curr[e][m]) * (1.0 + noise))).sqrt()
                } else {
                    (e_orig * q_mapped / ((1.0 + work.e_curr[e][m]) * (1.0 + q_mapped))).sqrt()
                };
                work.gain[e][m] = gain + f32::MIN_POSITIVE;
            }
            let (mut orig_sum, mut curr_sum) = (0.0f32, 0.0f32);
            for m in range.clone() {
                orig_sum += work.e_orig[e][m];
                curr_sum += work.e_curr[e][m];
            }
            let gain_max = (LIMITS[usize::from(params.limiter_gains & 3)]
                * ((f32::EPSILON + orig_sum) / (f32::EPSILON + curr_sum)).sqrt())
            .min(100_000.0);
            for m in range.clone() {
                let q_max = work.q_m[e][m] * gain_max / work.gain[e][m];
                work.q_m[e][m] = work.q_m[e][m].min(q_max);
                work.gain[e][m] = work.gain[e][m].min(gain_max);
            }
            let (mut orig_sum, mut total) = (0.0f32, 0.0f32);
            for m in range.clone() {
                orig_sum += work.e_orig[e][m];
                let noise = if delta && work.s_m[e][m] == 0.0 { work.q_m[e][m] * work.q_m[e][m] } else { 0.0 };
                total += work.e_curr[e][m] * work.gain[e][m] * work.gain[e][m] + work.s_m[e][m] * work.s_m[e][m] + noise;
            }
            let boost = ((f32::EPSILON + orig_sum) / (f32::EPSILON + total)).sqrt().min(1.584_893_2);
            for m in range {
                work.gain[e][m] *= boost;
                work.q_m[e][m] *= boost;
                work.s_m[e][m] *= boost;
            }
        }
    }
}

/// Assemblage (4.6.18.7.5) : gains lissés, bruit et sinusoïdes appliqués à X_high dans `y`.
pub(crate) fn assemble(y: &mut [[Complex; 64]; X_SLOTS], work: &HfWork, state: &mut HfState, data: &SbrChannelData, params: &AdjustParams<'_>) {
    const SMOOTH: [f32; 5] = [0.333_333_33, 0.301_502_83, 0.218_169_5, 0.115_163_83, 0.031_830_5];
    let tables = params.tables;
    let (kx, m_max) = (tables.kx, tables.m.min(MAX_BANDS));
    let smoothing = if params.smoothing_mode { 0 } else { 4 };
    let start = 2 * usize::from(data.t_env[0]);
    let mut noise_index = state.noise_index;
    let mut sine_index = state.sine_index;

    if params.reset {
        for i in 0..smoothing {
            state.g_temp[i + start][..m_max].copy_from_slice(&work.gain[0][..m_max]);
            state.q_temp[i + start][..m_max].copy_from_slice(&work.q_m[0][..m_max]);
        }
    } else if smoothing != 0 {
        let old = 2 * usize::from(data.t_env_old_end);
        for i in 0..4 {
            if old + i < TEMP_SLOTS && start + i < TEMP_SLOTS {
                state.g_temp[i + start] = state.g_temp[i + old];
                state.q_temp[i + start] = state.q_temp[i + old];
            }
        }
    }
    for e in 0..data.num_env {
        for i in 2 * usize::from(data.t_env[e])..2 * usize::from(data.t_env[e + 1]) {
            if smoothing + i < TEMP_SLOTS {
                state.g_temp[smoothing + i][..m_max].copy_from_slice(&work.gain[e][..m_max]);
                state.q_temp[smoothing + i][..m_max].copy_from_slice(&work.q_m[e][..m_max]);
            }
        }
    }
    let mut g_filtered = [0.0f32; MAX_BANDS];
    let mut q_filtered = [0.0f32; MAX_BANDS];
    for e in 0..data.num_env {
        let transient = e as i32 == data.e_a[0] || e as i32 == data.e_a[1];
        for i in 2 * usize::from(data.t_env[e])..2 * usize::from(data.t_env[e + 1]) {
            if i >= X_SLOTS || smoothing + i >= TEMP_SLOTS {
                break;
            }
            if smoothing != 0 && !transient {
                for m in 0..m_max {
                    let (mut g, mut q) = (0.0f32, 0.0f32);
                    for (j, &weight) in SMOOTH.iter().enumerate() {
                        g += state.g_temp[i + smoothing - j][m] * weight;
                        q += state.q_temp[i + smoothing - j][m] * weight;
                    }
                    g_filtered[m] = g;
                    q_filtered[m] = q;
                }
            } else {
                g_filtered[..m_max].copy_from_slice(&state.g_temp[i + smoothing][..m_max]);
                q_filtered[..m_max].copy_from_slice(&state.q_temp[i][..m_max]);
            }
            let row = &mut y[i];
            for m in 0..m_max {
                let source = work.x_high[kx + m][i + T_HF_ADJ];
                row[kx + m] = [source[0] * g_filtered[m], source[1] * g_filtered[m]];
            }
            let sines = &work.s_m[e];
            if !transient {
                // Bruit ou sinusoïde : phase de la sinusoïde selon l'indice, signe alterné.
                let (sine_re, mut sine_im) = match sine_index {
                    0 => (1.0f32, 0.0f32),
                    1 => (0.0, if kx & 1 == 1 { -1.0 } else { 1.0 }),
                    2 => (-1.0, 0.0),
                    _ => (0.0, if kx & 1 == 1 { 1.0 } else { -1.0 }),
                };
                let mut noise = noise_index;
                for m in 0..m_max {
                    noise = (noise + 1) & 0x1FF;
                    let value = &mut row[kx + m];
                    if sines[m] != 0.0 {
                        value[0] += sines[m] * sine_re;
                        value[1] += sines[m] * sine_im;
                    } else {
                        value[0] += q_filtered[m] * NOISE_TABLE[noise][0];
                        value[1] += q_filtered[m] * NOISE_TABLE[noise][1];
                    }
                    sine_im = -sine_im;
                }
            } else {
                // Enveloppe transitoire : sinusoïdes seules, sans bruit.
                let part = sine_index & 1;
                let first = if (sine_index + (kx & 1)) & 2 != 0 { -1.0f32 } else { 1.0 };
                for m in 0..m_max {
                    let sign = if part == 1 && m & 1 == 1 { -first } else { first };
                    row[kx + m][part] += sines[m] * sign;
                }
            }
            noise_index = (noise_index + m_max) & 0x1FF;
            sine_index = (sine_index + 1) & 3;
        }
    }
    state.noise_index = noise_index;
    state.sine_index = sine_index;
}

/// Signal QMF à synthétiser (4.6.18.8) : bande basse et bande haute de la trame précédente
/// jusqu'à la fin de sa dernière enveloppe, puis celles de la trame courante.
pub(crate) fn assemble_x(
    x: &mut [[Complex; 64]; X_SLOTS],
    previous_y: &[[Complex; 64]; X_SLOTS],
    current_y: &[[Complex; 64]; X_SLOTS],
    x_low: &[[Complex; LOW_SLOTS]; 32],
    kx: [usize; 2],
    m: [usize; 2],
    old_end: usize,
    slots: usize,
) {
    let split = (2 * old_end).saturating_sub(slots).min(X_SLOTS);
    for row in x.iter_mut() {
        row.fill([0.0; 2]);
    }
    let (kx0, end0) = (kx[0].min(32), (kx[0] + m[0]).min(64));
    let (kx1, end1) = (kx[1].min(32), (kx[1] + m[1]).min(64));
    for (i, row) in x.iter_mut().enumerate().take(split) {
        for k in 0..kx0 {
            row[k] = x_low[k][i + T_HF_ADJ];
        }
        for k in kx0..end0 {
            row[k] = previous_y.get(i + slots).map_or([0.0; 2], |old| old[k]);
        }
    }
    for (i, row) in x.iter_mut().enumerate().skip(split) {
        for k in 0..kx1 {
            row[k] = x_low[k][i + T_HF_ADJ];
        }
        if i < slots {
            for k in kx1..end1 {
                row[k] = current_y[i][k];
            }
        }
    }
}
