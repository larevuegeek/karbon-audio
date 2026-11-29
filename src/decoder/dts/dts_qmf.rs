//! Banc de synthèse QMF à 32 bandes et interpolation du canal LFE (ETSI TS 102 114, C.3.6
//! et C.3.7, coefficients de l'annexe D.8).
//!
//! Le pseudo-code de la norme (sommes A et B, puis modulation) calcule, pour chaque instant t,
//! X_t = ¼ · DCT-IV(x_t) sur 32 points : X_t[n] = ¼ Σ_k x_t[k] cos((2k+1)(2n+1)π/128). La
//! sortie vaut ensuite, avec U_t[i] = X_t[i] − X_t[31−i] et V_t[i] = −X_t[i] − X_t[31−i] :
//!   y_t[i] = Σ_{m<8} c[64m + i] U_{t−2m}[i] + c[64m + 32 + i] V_{t−1−2m}[i].
//! Seuls U et V des 16 derniers instants sont conservés.

use super::dts_qmf_tables::{LFE_FIR_64, LFE_FIR_128, QMF_NONPERFECT, QMF_PERFECT};
use std::ops::{Add, Mul, Neg, Sub};
use std::sync::LazyLock;

/// Sortie flottante : les échantillons PCM 24 bits de la norme ramenés dans [−1, 1].
const OUTPUT_SCALE: f32 = 1.0 / 8_388_608.0;
/// Gain `rScale` du banc (C.3.6, non chiffré par la norme) : 128·√2 donne le PCM 24 bits du
/// décodeur de référence avec la DCT-IV ci-dessus.
const QMF_GAIN: f64 = 128.0 * std::f64::consts::SQRT_2;
const SLOTS: usize = 16;

type Window = [[[f32; 32]; 2]; 8];

struct QmfTables {
    /// Rotations avant et après la FFT de la DCT-IV, ¼ inclus dans la première.
    pre: [(f32, f32); 16],
    post: [(f32, f32); 16],
    /// Rotations internes de la FFT 16 points (4 × 4) : W^(bc), W = e^(−2iπ/16).
    inner: [[(f32, f32); 4]; 4],
    /// Fenêtres à l'échelle de sortie : `[m][0]` = c[64m..64m+32], `[m][1]` = c[64m+32..64m+64].
    windows: [Window; 2],
}

static TABLES: LazyLock<QmfTables> = LazyLock::new(|| {
    use std::f64::consts::PI;
    let rotation =
        |angle: f64, scale: f64| ((scale * angle.cos()) as f32, (scale * angle.sin()) as f32);
    let pre = std::array::from_fn(|k| rotation(-PI * (k as f64 + 0.25) / 32.0, 0.25));
    let post = std::array::from_fn(|m| rotation(-PI * m as f64 / 32.0, 1.0));
    let inner = std::array::from_fn(|b| {
        std::array::from_fn(|c| rotation(-2.0 * PI * (b * c) as f64 / 16.0, 1.0))
    });
    let gain = QMF_GAIN * f64::from(OUTPUT_SCALE);
    let window = |table: &[f32; 512]| {
        let mut window = [[[0.0f32; 32]; 2]; 8];
        for (index, &value) in table.iter().enumerate() {
            window[index / 64][index % 64 / 32][index % 32] = (f64::from(value) * gain) as f32;
        }
        window
    };
    QmfTables {
        pre,
        post,
        inner,
        windows: [window(&QMF_NONPERFECT), window(&QMF_PERFECT)],
    }
});

/// État du banc de synthèse d'un canal.
pub(super) struct QmfSynthesis {
    u: [[f32; 32]; SLOTS],
    v: [[f32; 32]; SLOTS],
    /// Instant le plus récent dans `u` et `v`.
    slot: usize,
    perfect: bool,
}

impl QmfSynthesis {
    pub(super) fn new() -> Self {
        Self {
            u: [[0.0; 32]; SLOTS],
            v: [[0.0; 32]; SLOTS],
            slot: 0,
            perfect: false,
        }
    }

    pub(super) fn reset(&mut self) {
        self.u = [[0.0; 32]; SLOTS];
        self.v = [[0.0; 32]; SLOTS];
        self.slot = 0;
    }

    /// Change de banc ; l'historique de l'autre banc n'a plus de sens.
    pub(super) fn set_filter(&mut self, perfect: bool) {
        if perfect != self.perfect {
            self.reset();
            self.perfect = perfect;
        }
    }

    /// Produit 4 × 32 échantillons à partir de quatre instants successifs : `input[k]` porte les
    /// échantillons de la sous-bande k aux quatre instants. La DCT-IV traite les quatre
    /// instants à la fois (un instant par voie vectorielle), la fenêtre 32 sorties à la fois.
    #[inline]
    pub(super) fn synthesize4(&mut self, input: &[Quad; 32], output: &mut [[f32; 32]]) {
        let tables = &*TABLES;
        let x = dct_iv(tables, input);
        let window = &tables.windows[usize::from(self.perfect)];
        for (lane, output) in output.iter_mut().enumerate().take(4) {
            let slot = (self.slot + 1) % SLOTS;
            self.slot = slot;
            let (u, v) = (&mut self.u[slot], &mut self.v[slot]);
            for i in 0..32 {
                let (left, right) = (x[i].0[lane], x[31 - i].0[lane]);
                u[i] = left - right;
                v[i] = -left - right;
            }
            let mut sum = [0.0f32; 32];
            for (m, [even_coefficients, odd_coefficients]) in window.iter().enumerate() {
                let even = &self.u[(slot + SLOTS - 2 * m) & (SLOTS - 1)];
                let odd = &self.v[(slot + SLOTS - 1 - 2 * m) & (SLOTS - 1)];
                for i in 0..32 {
                    sum[i] += even_coefficients[i] * even[i] + odd_coefficients[i] * odd[i];
                }
            }
            *output = sum;
        }
    }
}

/// Quatre valeurs traitées ensemble ; les opérations élément par élément se vectorisent.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Quad(pub [f32; 4]);

impl Add for Quad {
    type Output = Self;
    #[inline(always)]
    fn add(self, other: Self) -> Self {
        Self(std::array::from_fn(|lane| self.0[lane] + other.0[lane]))
    }
}

impl Sub for Quad {
    type Output = Self;
    #[inline(always)]
    fn sub(self, other: Self) -> Self {
        Self(std::array::from_fn(|lane| self.0[lane] - other.0[lane]))
    }
}

impl Mul<f32> for Quad {
    type Output = Self;
    #[inline(always)]
    fn mul(self, factor: f32) -> Self {
        Self(self.0.map(|value| value * factor))
    }
}

impl Neg for Quad {
    type Output = Self;
    #[inline(always)]
    fn neg(self) -> Self {
        Self(self.0.map(|value| -value))
    }
}

/// Valeur scalaire ou vectorielle acceptée par la DCT-IV.
pub(super) trait Lane:
    Copy
    + Default
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<f32, Output = Self>
    + Neg<Output = Self>
{
}

impl<T> Lane for T where
    T: Copy + Default + Add<Output = T> + Sub<Output = T> + Mul<f32, Output = T> + Neg<Output = T>
{
}

/// DCT-IV 32 points (¼ inclus) par une FFT complexe de 16 points :
/// z[k] = (x[2k] + i·x[31−2k])·¼e^(−iπ(k+¼)/32), Z = FFT16(z), w[m] = Z[m]·e^(−iπm/32),
/// puis X[2m] = Re w[m] et X[31−2m] = −Im w[m].
#[inline(always)]
fn dct_iv<T: Lane>(tables: &QmfTables, input: &[T; 32]) -> [T; 32] {
    let mut re = [T::default(); 16];
    let mut im = [T::default(); 16];
    for k in 0..16 {
        let (a, b) = (input[2 * k], input[31 - 2 * k]);
        let (c, s) = tables.pre[k];
        re[k] = a * c - b * s;
        im[k] = a * s + b * c;
    }
    // Premier étage : DFT 4 points sur k = 4a + b (a varie), puis rotation W^(bc).
    let mut tr = [[T::default(); 4]; 4];
    let mut ti = [[T::default(); 4]; 4];
    for b in 0..4 {
        let (yr, yi) = dft4(
            [re[b], re[4 + b], re[8 + b], re[12 + b]],
            [im[b], im[4 + b], im[8 + b], im[12 + b]],
        );
        for c in 0..4 {
            let (wr, wi) = tables.inner[b][c];
            tr[c][b] = yr[c] * wr - yi[c] * wi;
            ti[c][b] = yr[c] * wi + yi[c] * wr;
        }
    }
    // Second étage : DFT 4 points sur b, sortie Z[c + 4d].
    let mut x = [T::default(); 32];
    for c in 0..4 {
        let (zr, zi) = dft4(tr[c], ti[c]);
        for d in 0..4 {
            let m = c + 4 * d;
            let (pc, ps) = tables.post[m];
            x[2 * m] = zr[d] * pc - zi[d] * ps;
            x[31 - 2 * m] = -(zr[d] * ps + zi[d] * pc);
        }
    }
    x
}

/// DFT 4 points : P[c] = Σ_a p[a]·(−i)^(ac).
#[inline(always)]
fn dft4<T: Lane>(re: [T; 4], im: [T; 4]) -> ([T; 4], [T; 4]) {
    let (sum02_re, sum02_im) = (re[0] + re[2], im[0] + im[2]);
    let (dif02_re, dif02_im) = (re[0] - re[2], im[0] - im[2]);
    let (sum13_re, sum13_im) = (re[1] + re[3], im[1] + im[3]);
    let (dif13_re, dif13_im) = (re[1] - re[3], im[1] - im[3]);
    (
        [
            sum02_re + sum13_re,
            dif02_re + dif13_im,
            sum02_re - sum13_re,
            dif02_re - dif13_im,
        ],
        [
            sum02_im + sum13_im,
            dif02_im - dif13_re,
            sum02_im - sum13_im,
            dif02_im + dif13_re,
        ],
    )
}

/// Échantillons décimés du LFE gardés d'une trame à l'autre (512 coefficients / 64).
pub(super) const LFE_HISTORY: usize = 8;

/// Interpolation du LFE : chaque échantillon décimé en donne `factor` (64 ou 128), par
/// y[n·factor + k] = Σ_j lfe[n − j] · c[k + j·factor], j < 512 / factor.
/// `decimated` commence par `LFE_HISTORY` échantillons d'historique.
pub(super) fn interpolate_lfe(decimated: &[f32], factor: usize, output: &mut [f32]) {
    let coefficients: &[f32; 512] = if factor == 128 {
        &LFE_FIR_128
    } else {
        &LFE_FIR_64
    };
    for (index, block) in output.chunks_exact_mut(factor).enumerate() {
        let current = LFE_HISTORY + index;
        block.fill(0.0);
        // Accumulation par prise du filtre, vectorisée sur les `factor` sorties.
        for (tap, phase) in coefficients.chunks_exact(factor).enumerate() {
            let sample = decimated[current - tap] * OUTPUT_SCALE;
            for (value, &coefficient) in block.iter_mut().zip(phase) {
                *value += sample * coefficient;
            }
        }
    }
}

#[cfg(test)]
#[path = "dts_qmf_tests.rs"]
mod tests;
