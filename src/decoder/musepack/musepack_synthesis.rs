//! Requantification (échantillon × pas × facteur d'échelle, puis milieu/côté) et banc de
//! synthèse polyphasé à 32 sous-bandes en virgule flottante (transformée rapide de Byeong Gi
//! Lee, fenêtre de 512 points), portés de libmpcdec (BSD, voir `musepack_tables.rs`). Sortie
//! normalisée dans [−1, 1]. Les constantes reprennent les littéraux de libmpcdec chiffre pour
//! chiffre, pour un arrondi flottant identique.
#![allow(clippy::excessive_precision)]

use super::musepack_frame::{BAND_SAMPLES, BANDS, FrameState};
use super::musepack_tables::{CC, WINDOW};

/// Historique de synthèse : 15 tranches de 64 valeurs conservées entre deux trames.
const HISTORY: usize = 960;
const V_MEMORY: usize = 2304;

/// Facteurs d'échelle : 1/32 768 · q^(indice − 1), q = 0,832 98… (≈ 1,58 dB par pas), sur
/// des indices signés rangés modulo 256.
fn scale_factors() -> [f32; 256] {
    const STEP: f64 = 0.832_980_664_765_826_739_61;
    let factor = 1.0 / f64::from(1 << 15);
    let mut table = [0f32; 256];
    table[1] = factor as f32;
    let (mut up, mut down) = (factor * STEP, factor / STEP);
    for n in 1..=128i32 {
        table[usize::from((1 + n) as u8)] = up as f32;
        table[usize::from((1 - n) as u8)] = down as f32;
        up *= STEP;
        down *= 1.0 / STEP;
    }
    table
}

pub(super) struct Synthesis {
    scale: [f32; 256],
    /// Sous-bandes requantifiées : [canal][tranche][sous-bande].
    y: [[[f32; BANDS]; BAND_SAMPLES]; 2],
    v: [Vec<f32>; 2],
}

impl Synthesis {
    pub(super) fn new() -> Self {
        Self {
            scale: scale_factors(),
            y: [[[0.0; BANDS]; BAND_SAMPLES]; 2],
            v: [vec![0.0; V_MEMORY + HISTORY], vec![0.0; V_MEMORY + HISTORY]],
        }
    }

    /// Oublie l'historique du banc de synthèse.
    pub(super) fn reset(&mut self) {
        for v in &mut self.v {
            v.fill(0.0);
        }
    }

    /// Trame muette (fin de flux : vidange du banc).
    pub(super) fn clear_bands(&mut self) {
        self.y = [[[0.0; BANDS]; BAND_SAMPLES]; 2];
    }

    fn factor(&self, res: i32, scf: i32) -> f32 {
        CC[(res + 1) as usize] * self.scale[(scf & 0xFF) as usize]
    }

    /// Sous-bandes de la trame décodée, jusqu'à la sous-bande `last` comprise.
    pub(super) fn requantize(&mut self, frame: &FrameState) {
        self.clear_bands();
        for band in 0..=frame.last_band() {
            let (res_l, res_r) = (frame.res[0][band], frame.res[1][band]);
            for (part, range) in [(0, 0..12), (1, 12..24), (2, 24..36)] {
                let fac_l = if res_l != 0 { self.factor(res_l, frame.scf[0][band][part]) } else { 0.0 };
                let fac_r = if res_r != 0 { self.factor(res_r, frame.scf[1][band][part]) } else { 0.0 };
                for index in range {
                    let left = fac_l * f32::from(frame.q[0][band][index]);
                    let right = fac_r * f32::from(frame.q[1][band][index]);
                    let (left, right) = if frame.ms_flag[band] { (left + right, left - right) } else { (left, right) };
                    self.y[0][index][band] = left;
                    self.y[1][index][band] = right;
                }
            }
        }
    }

    /// 1 152 échantillons par canal dans `planes[channel][..1152]`.
    pub(super) fn synthesize(&mut self, planes: &mut [Vec<f32>]) {
        for (channel, plane) in planes.iter_mut().enumerate().take(2) {
            let v = &mut self.v[channel];
            v.copy_within(0..HISTORY, V_MEMORY);
            let mut position = V_MEMORY;
            for (slot, samples) in self.y[channel].iter().enumerate() {
                position -= 64;
                compute_new_v(samples, &mut v[position..position + 64]);
                let output = &mut plane[slot * 32..slot * 32 + 32];
                for (k, (sample, window)) in output.iter_mut().zip(WINDOW.iter()).enumerate() {
                    let base = position + k;
                    *sample = v[base] * window[0]
                        + v[base + 96] * window[1]
                        + v[base + 128] * window[2]
                        + v[base + 224] * window[3]
                        + v[base + 256] * window[4]
                        + v[base + 352] * window[5]
                        + v[base + 384] * window[6]
                        + v[base + 480] * window[7]
                        + v[base + 512] * window[8]
                        + v[base + 608] * window[9]
                        + v[base + 640] * window[10]
                        + v[base + 736] * window[11]
                        + v[base + 768] * window[12]
                        + v[base + 864] * window[13]
                        + v[base + 896] * window[14]
                        + v[base + 992] * window[15];
                }
            }
        }
    }
}

/// Nouvelles valeurs V d'une tranche (ISO 11172-3), par la transformée rapide de Lee.
#[allow(clippy::too_many_lines)]
fn compute_new_v(sample: &[f32; BANDS], v: &mut [f32]) {
    let s = sample;
    // Partie paire.
    let a: [f32; 16] = std::array::from_fn(|i| s[i] + s[31 - i]);
    let mut b = [0f32; 16];
    for i in 0..8 {
        b[i] = a[i] + a[15 - i];
    }
    const C1: [f32; 8] = [0.5024192929, 0.5224986076, 0.5669440627, 0.6468217969, 0.7881546021, 1.0606776476, 1.7224471569, 5.1011486053];
    for i in 0..8 {
        b[8 + i] = (a[i] - a[15 - i]) * C1[i];
    }
    let a = lee_stage(&b);
    let (a00, a01, a02, a03, a04, a05, a06, a07) = (a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]);
    let (a08, a09, a10, a11, a12, a13, a14, a15) = (a[8], a[9], a[10], a[11], a[12], a[13], a[14], a[15]);
    v[48] = -a00;
    v[0] = a01;
    v[8] = a03;
    v[40] = -a02 - v[8];
    v[12] = a07;
    v[4] = a05 + v[12];
    v[36] = -(v[4] + a06);
    v[44] = -a04 - a06 - a07;
    v[14] = a15;
    v[10] = a11 + v[14];
    v[6] = v[10] + a13;
    v[2] = a09 + a13 + a15;
    v[34] = -v[2] - a14;
    v[38] = v[34] + a09 - a10 - a11;
    let tmp = -(a12 + a14 + a15);
    v[46] = tmp - a08;
    v[42] = tmp - a10 - a11;

    // Partie impaire.
    const C0: [f32; 16] = [
        0.5006030202, 0.5054709315, 0.5154473186, 0.5310425758, 0.5531039238, 0.5829349756, 0.6225041151, 0.6748083234,
        0.7445362806, 0.8393496275, 0.9725682139, 1.1694399118, 1.4841645956, 2.0577809811, 3.4076085091, 10.1900081635,
    ];
    let a: [f32; 16] = std::array::from_fn(|i| (s[i] - s[31 - i]) * C0[i]);
    let mut b = [0f32; 16];
    for i in 0..8 {
        b[i] = a[i] + a[15 - i];
        b[8 + i] = (a[i] - a[15 - i]) * C1[i];
    }
    let a = lee_stage(&b);
    let (a00, a01, a02, a03, a04, a05, a06, a07) = (a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]);
    let (a08, a09, a10, a11, a12, a13, a14, a15) = (a[8], a[9], a[10], a[11], a[12], a[13], a[14], a[15]);
    v[15] = a15;
    v[13] = a07 + v[15];
    v[11] = v[13] + a11;
    v[5] = v[11] + a05 + a13;
    v[9] = a03 + a11 + a15;
    v[7] = v[9] + a13;
    v[1] = a01 + a09 + a13 + a15;
    v[33] = -v[1] - a14;
    v[3] = a05 + a07 + a09 + a13 + a15;
    v[35] = -v[3] - a06 - a14;
    let mut tmp = -(a10 + a11 + a13 + a14 + a15);
    v[37] = tmp - a05 - a06 - a07;
    v[39] = tmp - a02 - a03;
    tmp += a13 - a12;
    v[41] = tmp - a02 - a03;
    v[43] = tmp - a04 - a06 - a07;
    let tmp = -(a08 + a12 + a14 + a15);
    v[47] = tmp - a00;
    v[45] = tmp - a04 - a06 - a07;

    for i in 0..16 {
        v[32 - i] = -v[i];
    }
    for i in 0..15 {
        v[63 - i] = v[33 + i];
    }
}

/// Trois étages communs aux parties paire et impaire.
#[inline(always)]
fn lee_stage(b: &[f32; 16]) -> [f32; 16] {
    const C2: [f32; 4] = [0.5097956061, 0.6013448834, 0.8999761939, 2.5629155636];
    const C3: [f32; 2] = [0.5411961079, 1.3065630198];
    const C4: f32 = 0.7071067691;
    let mut a = [0f32; 16];
    for half in 0..2 {
        let o = half * 8;
        for i in 0..4 {
            a[o + i] = b[o + i] + b[o + 7 - i];
            a[o + 4 + i] = (b[o + i] - b[o + 7 - i]) * C2[i];
        }
    }
    let mut c = [0f32; 16];
    for quarter in 0..4 {
        let o = quarter * 4;
        c[o] = a[o] + a[o + 3];
        c[o + 1] = a[o + 1] + a[o + 2];
        c[o + 2] = (a[o] - a[o + 3]) * C3[0];
        c[o + 3] = (a[o + 1] - a[o + 2]) * C3[1];
    }
    let mut out = [0f32; 16];
    for pair in 0..8 {
        let o = pair * 2;
        out[o] = c[o] + c[o + 1];
        out[o + 1] = (c[o] - c[o + 1]) * C4;
    }
    out
}
