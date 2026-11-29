//! MDCT inverse complète du banc de synthèse LBR (clause 9.6.4) : `n` coefficients donnent
//! `2n` échantillons, y[k] = scale · Σ X[m] · cos(π/n · (k + 1/2 + n/2) · (m + 1/2)).
//! Calculée par une DCT-IV de taille n, elle-même ramenée à une FFT complexe de n/2 points
//! (base 2, parties réelle et imaginaire séparées).

use std::f64::consts::PI;

/// Facteurs (cos, sin) d'un angle, en simple précision.
fn rotation(angle: f64) -> (f32, f32) {
    (angle.cos() as f32, angle.sin() as f32)
}

pub(super) struct LbrImdct {
    size: usize,
    /// Rotation avant la FFT (e^{-iπk/n}), rangée dans l'ordre binaire inversé.
    pre: Vec<(usize, f32, f32)>,
    /// Rotation après la FFT (e^{-iπ(4k+1)/4n}), échelle comprise.
    post: Vec<(f32, f32)>,
    /// Facteurs de chaque étage de la FFT (longueur 4 et plus), parties réelle et imaginaire.
    stages: Vec<(Vec<f32>, Vec<f32>)>,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl LbrImdct {
    /// Transformée de `size` coefficients (puissance de 2, 4 au moins).
    pub(super) fn new(size: usize, scale: f32) -> Self {
        let half = size / 2;
        let bits = half.trailing_zeros();
        let pre = (0..half)
            .map(|k| {
                let target = if bits == 0 {
                    0
                } else {
                    k.reverse_bits() >> (usize::BITS - bits)
                };
                let (c, s) = rotation(-PI * k as f64 / size as f64);
                (target, c, s)
            })
            .collect();
        let post = (0..half)
            .map(|k| {
                let (c, s) = rotation(-PI * (4 * k + 1) as f64 / (4 * size) as f64);
                (c * scale, s * scale)
            })
            .collect();
        let mut stages = Vec::new();
        let mut length = 4;
        while length <= half {
            let (re, im) = (0..length / 2)
                .map(|j| rotation(-2.0 * PI * j as f64 / length as f64))
                .unzip();
            stages.push((re, im));
            length *= 2;
        }
        Self {
            size,
            pre,
            post,
            stages,
            re: vec![0.0; half],
            im: vec![0.0; half],
        }
    }

    pub(super) fn size(&self) -> usize {
        self.size
    }

    /// `input` : `size` coefficients ; `output` : `2·size` échantillons.
    pub(super) fn inverse(&mut self, input: &[f32], output: &mut [f32]) {
        let n = self.size;
        let half = n / 2;
        let (re, im) = (&mut self.re[..half], &mut self.im[..half]);
        // DCT-IV : z[k] = (x[2k] + i·x[n-1-2k]) · e^{-iπk/n}.
        for (k, &(target, c, s)) in self.pre.iter().enumerate() {
            let (a, b) = (input[2 * k], input[n - 1 - 2 * k]);
            re[target] = a * c - b * s;
            im[target] = a * s + b * c;
        }
        // Premier étage (longueur 2), sans rotation.
        for (pr, pi) in re
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(im.as_chunks_mut::<2>().0)
        {
            let (ar, ai, br, bi) = (pr[0], pi[0], pr[1], pi[1]);
            pr[0] = ar + br;
            pi[0] = ai + bi;
            pr[1] = ar - br;
            pi[1] = ai - bi;
        }
        for (wr, wi) in &self.stages {
            let length = wr.len() * 2;
            for (block_re, block_im) in re.chunks_exact_mut(length).zip(im.chunks_exact_mut(length))
            {
                let (low_re, high_re) = block_re.split_at_mut(length / 2);
                let (low_im, high_im) = block_im.split_at_mut(length / 2);
                for j in 0..length / 2 {
                    let (c, s) = (wr[j], wi[j]);
                    let (br, bi) = (high_re[j], high_im[j]);
                    let (tr, ti) = (br * c - bi * s, br * s + bi * c);
                    let (ar, ai) = (low_re[j], low_im[j]);
                    low_re[j] = ar + tr;
                    low_im[j] = ai + ti;
                    high_re[j] = ar - tr;
                    high_im[j] = ai - ti;
                }
            }
        }
        // u[2k] = Re(Z·w), u[n-1-2k] = -Im(Z·w), placés par les symétries de l'IMDCT :
        // y[m - n/2] = u[m] (m ≥ n/2) ou y[m + 3n/2] = -u[m] (m < n/2), et y[3n/2-1-m] = -u[m].
        let output = &mut output[..2 * n];
        let mut place = |m: usize, value: f32| {
            if m >= half {
                output[m - half] = value;
            } else {
                output[m + 3 * half] = -value;
            }
            output[3 * half - 1 - m] = -value;
        };
        for (k, &(c, s)) in self.post.iter().enumerate() {
            let (r, i) = (re[k], im[k]);
            place(2 * k, r * c - i * s);
            place(n - 1 - 2 * k, -(r * s + i * c));
        }
    }
}

#[cfg(test)]
#[path = "dts_lbr_imdct_tests.rs"]
mod tests;
