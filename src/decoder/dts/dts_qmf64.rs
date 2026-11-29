//! Banc de synthèse flottant à 64 bandes (X96 avec perte), aligné sur la sortie flottante du
//! décodeur de référence : entrée k changée de signe quand (k − 1) & 2, transformée
//! Y[n] = −Σ_k x[k]·cos(π/64·(n + ½ + 64)(k + ½)) (moitié centrale d'une IMDCT), rangée dans
//! un historique circulaire de 1024 valeurs, fenêtre de l'annexe D.9 à demi-sommes reportées
//! à l'instant suivant. (Sa sortie s'écarte de celle du banc entier `dts_qmf_fixed` sur
//! certains contenus : la sortie avec perte suit le flottant, l'XLL l'entier.)
//!
//! Y[n] = (−1)^n·DCT-IV(w)[n] avec w[k] = s(63−k)·(−1)^(63−k)·x[63−k] ; la DCT-IV à 64 points
//! passe par une FFT complexe de 32 points, quatre instants à la fois (comme `dts_qmf`).

use super::dts_qmf::{Lane, Quad};
use super::dts_qmf64_tables::QMF64;
use std::sync::LazyLock;

/// Échelle de sortie : sous-bandes entières de 24 bits ramenées dans [−1, 1].
const OUTPUT_SCALE: f32 = 1.0 / 65_536.0;
const SIZE: usize = 64;
const HALF: usize = SIZE / 2;

/// Permutation de la FFT à 32 points : index à 5 bits renversés.
const BIT_REVERSED: [usize; HALF] = {
    let mut table = [0; HALF];
    let mut index = 0;
    while index < HALF {
        table[index] = (index as u32).reverse_bits() as usize >> (32 - 5);
        index += 1;
    }
    table
};

struct Tables {
    /// Signe appliqué à l'entrée k : s(k)·(−1)^k.
    input_sign: [f32; SIZE],
    /// Rotations avant (e^(−iπ(k+¼)/64)) et après (e^(−iπm/64)) la FFT.
    pre: [(f32, f32); HALF],
    post: [(f32, f32); HALF],
    /// Facteurs de la FFT à 32 points : e^(−2iπj/32).
    twiddles: [(f32, f32); HALF / 2],
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    use std::f64::consts::PI;
    let rotation = |angle: f64| (angle.cos() as f32, angle.sin() as f32);
    Tables {
        input_sign: std::array::from_fn(|k| {
            let sign = if (k as i32 - 1) & 2 != 0 { -1.0 } else { 1.0 };
            if k % 2 == 1 { -sign } else { sign }
        }),
        pre: std::array::from_fn(|k| rotation(-PI * (k as f64 + 0.25) / SIZE as f64)),
        post: std::array::from_fn(|m| rotation(-PI * m as f64 / SIZE as f64)),
        twiddles: std::array::from_fn(|j| rotation(-2.0 * PI * j as f64 / HALF as f64)),
    }
});

/// Étage de la FFT : papillons de longueur `LENGTH` (bornes constantes, déroulées et
/// vectorisées par le compilateur).
#[inline(always)]
fn fft_stage<T: Lane, const LENGTH: usize>(
    re: &mut [T; HALF],
    im: &mut [T; HALF],
    twiddles: &[(f32, f32); HALF / 2],
) {
    let step = HALF / LENGTH;
    for start in (0..HALF).step_by(LENGTH) {
        for offset in 0..LENGTH / 2 {
            let (wr, wi) = twiddles[offset * step];
            let (a, b) = (start + offset, start + offset + LENGTH / 2);
            let tr = re[b] * wr - im[b] * wi;
            let ti = re[b] * wi + im[b] * wr;
            re[b] = re[a] - tr;
            im[b] = im[a] - ti;
            re[a] = re[a] + tr;
            im[a] = im[a] + ti;
        }
    }
}

/// DCT-IV à 64 points : X[n] = Σ_k x[k]·cos(π/64·(n + ½)(k + ½)), par une FFT complexe de 32
/// points (décimation temporelle) ; scalaire ou quatre instants à la fois (un par voie).
#[inline(always)]
fn dct_iv<T: Lane>(tables: &Tables, input: &[T; SIZE]) -> [T; SIZE] {
    let mut re = [T::default(); HALF];
    let mut im = [T::default(); HALF];
    // Rotation avant, rangée directement dans l'ordre à bits renversés.
    for k in 0..HALF {
        let (a, b) = (input[2 * k], input[SIZE - 1 - 2 * k]);
        let (c, s) = tables.pre[k];
        let target = BIT_REVERSED[k];
        re[target] = a * c - b * s;
        im[target] = a * s + b * c;
    }
    let twiddles = &tables.twiddles;
    fft_stage::<T, 2>(&mut re, &mut im, twiddles);
    fft_stage::<T, 4>(&mut re, &mut im, twiddles);
    fft_stage::<T, 8>(&mut re, &mut im, twiddles);
    fft_stage::<T, 16>(&mut re, &mut im, twiddles);
    fft_stage::<T, 32>(&mut re, &mut im, twiddles);
    let mut output = [T::default(); SIZE];
    for m in 0..HALF {
        let (c, s) = tables.post[m];
        output[2 * m] = re[m] * c - im[m] * s;
        output[SIZE - 1 - 2 * m] = -(re[m] * s + im[m] * c);
    }
    output
}

/// Blocs de 64 valeurs de l'historique circulaire (1024 valeurs).
const BLOCKS: usize = 16;

pub(super) struct Qmf64Synthesis {
    /// Historique circulaire, par blocs de 64 valeurs.
    history: Box<[[f32; SIZE]; BLOCKS]>,
    /// Bloc de l'instant courant.
    offset: usize,
    carry: [f32; 64],
}

impl Qmf64Synthesis {
    pub(super) fn new() -> Self {
        Self {
            history: Box::new([[0.0; SIZE]; BLOCKS]),
            offset: 0,
            carry: [0.0; 64],
        }
    }

    pub(super) fn reset(&mut self) {
        self.history.fill([0.0; SIZE]);
        self.offset = 0;
        self.carry = [0.0; 64];
    }

    /// 64 échantillons à partir d'un échantillon de chacune des 64 sous-bandes.
    #[cfg(test)]
    pub(super) fn synthesize(&mut self, input: &[i32; 64], output: &mut [f32]) {
        let tables = &*TABLES;
        let reversed: [f32; SIZE] =
            std::array::from_fn(|k| input[SIZE - 1 - k] as f32 * tables.input_sign[SIZE - 1 - k]);
        let transformed = dct_iv(tables, &reversed);
        self.window(&transformed, output);
    }

    /// 4 × 64 échantillons à partir de quatre instants successifs : `input[k]` porte les
    /// échantillons de la sous-bande k aux quatre instants. Les transformées des quatre
    /// instants sont calculées ensemble (une voie vectorielle chacune, calcul identique à
    /// celui d'un instant seul), puis fenêtrées l'une après l'autre.
    pub(super) fn synthesize4(&mut self, input: &[Quad; SIZE], output: &mut [[f32; SIZE]]) {
        let tables = &*TABLES;
        let reversed: [Quad; SIZE] =
            std::array::from_fn(|k| input[SIZE - 1 - k] * tables.input_sign[SIZE - 1 - k]);
        let transformed = dct_iv(tables, &reversed);
        for (lane, output) in output.iter_mut().enumerate().take(4) {
            let values: [f32; SIZE] = std::array::from_fn(|n| transformed[n].0[lane]);
            self.window(&values, output);
        }
    }

    /// Range la transformée d'un instant dans l'historique et applique la fenêtre :
    /// y[i] = report[i] − Σ_j w[i + 128j]·h[31 − i + 128j], y[32 + i] = report[32 + i] +
    /// Σ_j w[32 + i + 128j]·h[i + 128j] ; les sommes en w[64 + …] et w[96 + …] sont reportées
    /// à l'instant suivant. Chaque pas j lit un bloc de 64 valeurs de l'historique ; j croît
    /// pour chaque sortie (ordre des sommes du décodeur de référence).
    #[inline(always)]
    fn window(&mut self, transformed: &[f32; SIZE], output: &mut [f32]) {
        let offset = self.offset;
        let current = &mut self.history[offset];
        for (n, (value, &source)) in current.iter_mut().zip(transformed).enumerate() {
            *value = if n % 2 == 1 { -source } else { source };
        }
        let (windows, _) = QMF64.as_chunks::<128>();
        let mut a: [f32; HALF] = std::array::from_fn(|i| self.carry[i]);
        let mut b: [f32; HALF] = std::array::from_fn(|i| self.carry[i + 32]);
        let mut c = [0.0f32; HALF];
        let mut d = [0.0f32; HALF];
        for (step, w) in windows.iter().enumerate() {
            let block = &self.history[(offset + 2 * step) % BLOCKS];
            for i in 0..HALF {
                a[i] -= w[i] * block[HALF - 1 - i];
                b[i] += w[i + 32] * block[i];
                c[i] += w[i + 64] * block[HALF + i];
                d[i] += w[i + 96] * block[SIZE - 1 - i];
            }
        }
        for i in 0..HALF {
            output[i] = a[i] * OUTPUT_SCALE;
            output[i + 32] = b[i] * OUTPUT_SCALE;
        }
        self.carry[..HALF].copy_from_slice(&c);
        self.carry[HALF..].copy_from_slice(&d);
        self.offset = (offset + BLOCKS - 1) % BLOCKS;
    }
}

#[cfg(test)]
#[path = "dts_qmf64_tests.rs"]
mod tests;
