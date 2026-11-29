//! MDCT inverse de Vorbis, sans facteur d'échelle :
//! y[n] = Σ X[k] cos(π/(2N) · (2n + 1 + N/2) · (2k + 1)), N échantillons pour N/2 coefficients.
//!
//! Calcul par une transformée de Fourier complexe de N/4 points : la moitié centrale de la
//! sortie est une DCT-IV, obtenue par pré-rotation, transformée et post-rotation ; le reste
//! s'en déduit par symétrie.

use std::f64::consts::PI;

pub(crate) struct VorbisImdct {
    /// Taille du bloc N.
    size: usize,
    /// e^{iπ(k + 1/8)/M}, partagé par la pré- et la post-rotation.
    rotation_re: Vec<f32>,
    rotation_im: Vec<f32>,
    /// Facteurs e^{+2iπk/s} des étages de taille s ≥ 8, à la suite (s/2 valeurs chacun,
    /// l'étage de demi-taille h commence à l'indice h - 4).
    twiddle_re: Vec<f32>,
    twiddle_im: Vec<f32>,
    /// Permutation par renversement des bits d'indice.
    reversed: Vec<u16>,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl VorbisImdct {
    /// `size` : puissance de deux, de 64 à 8192.
    pub(crate) fn new(size: usize) -> Self {
        let half = size / 2;
        let length = size / 4;
        let bits = length.trailing_zeros();
        let rotation = (0..length).map(|k| PI * (k as f64 + 0.125) / half as f64);
        let mut twiddle = Vec::with_capacity(length);
        let mut stage = 8;
        while stage <= length {
            twiddle.extend((0..stage / 2).map(|k| 2.0 * PI * k as f64 / stage as f64));
            stage *= 2;
        }
        let twiddle = twiddle.into_iter();
        Self {
            size,
            rotation_re: rotation.clone().map(|angle| angle.cos() as f32).collect(),
            rotation_im: rotation.map(|angle| angle.sin() as f32).collect(),
            twiddle_re: twiddle.clone().map(|angle| angle.cos() as f32).collect(),
            twiddle_im: twiddle.map(|angle| angle.sin() as f32).collect(),
            reversed: (0..length)
                .map(|index| (index.reverse_bits() >> (usize::BITS - bits)) as u16)
                .collect(),
            re: vec![0.0; length],
            im: vec![0.0; length],
        }
    }

    /// `spectrum` : N/2 coefficients ; `middle` : les N/2 échantillons centraux y[N/4..3N/4].
    /// Le reste s'en déduit : y[n] = -y[N/2-1-n] (n < N/4), y[n] = y[3N/2-1-n] (n ≥ 3N/4).
    pub(crate) fn transform(&mut self, spectrum: &[f32], middle: &mut [f32]) {
        let size = self.size;
        let half = size / 2;
        let quarter = size / 4;
        let spectrum = &spectrum[..half];

        // Pré-rotation de t_j = X[M-1-2j] + i·X[2j], rangée à l'indice renversé.
        let re = &mut self.re[..quarter];
        let im = &mut self.im[..quarter];
        for ((((even, odd), &c), &s), &target) in spectrum
            .chunks_exact(2)
            .zip(spectrum.rchunks_exact(2))
            .zip(&self.rotation_re)
            .zip(&self.rotation_im)
            .zip(&self.reversed)
        {
            let (a, b) = (odd[1], even[0]);
            let target = usize::from(target);
            re[target] = a * c - b * s;
            im[target] = a * s + b * c;
        }

        self.fft();

        // Post-rotation : S_p donne y[N/4 + 2p] et y[3N/4 - 1 - 2p] ; les indices p et
        // N/4 - 1 - p remplissent deux paires voisines, l'une au début, l'autre à la fin.
        let middle = &mut middle[..half];
        let (front, back) = middle.split_at_mut(quarter);
        let eighth = quarter / 2;
        let (re_low, re_high) = self.re[..quarter].split_at(eighth);
        let (im_low, im_high) = self.im[..quarter].split_at(eighth);
        let (rot_re_low, rot_re_high) = self.rotation_re.split_at(eighth);
        let (rot_im_low, rot_im_high) = self.rotation_im.split_at(eighth);
        for (((((((front, back), &x), &y), &c), &s), (&x2, &y2)), (&c2, &s2)) in front
            .chunks_exact_mut(2)
            .zip(back.rchunks_exact_mut(2))
            .zip(re_low)
            .zip(im_low)
            .zip(rot_re_low)
            .zip(rot_im_low)
            .zip(re_high.iter().rev().zip(im_high.iter().rev()))
            .zip(rot_re_high.iter().rev().zip(rot_im_high.iter().rev()))
        {
            // p : front[0] = y[N/4 + 2p], back[1] = y[3N/4 - 1 - 2p].
            front[0] = x * c - y * s;
            back[1] = -(x * s + y * c);
            // q = N/4 - 1 - p : back[0] = y[N/4 + 2q], front[1] = y[3N/4 - 1 - 2q].
            back[0] = x2 * c2 - y2 * s2;
            front[1] = -(x2 * s2 + y2 * c2);
        }
    }

    /// Sortie complète de N échantillons (vérifications).
    #[cfg(test)]
    pub(crate) fn transform_full(&mut self, spectrum: &[f32], output: &mut [f32]) {
        let (half, quarter) = (self.size / 2, self.size / 4);
        let output = &mut output[..self.size];
        self.transform(spectrum, &mut output[quarter..quarter + half]);
        let (first, rest) = output.split_at_mut(half);
        let (outer, inner) = first.split_at_mut(quarter);
        for (value, &mirror) in outer.iter_mut().zip(inner.iter().rev()) {
            *value = -mirror;
        }
        let (inner, outer) = rest.split_at_mut(quarter);
        for (value, &mirror) in outer.iter_mut().zip(inner.iter().rev()) {
            *value = mirror;
        }
    }

    /// Transformée inverse en place (exposant positif, sans normalisation), entrée permutée.
    fn fft(&mut self) {
        let length = self.re.len();
        let re = &mut self.re[..];
        let im = &mut self.im[..];
        // Trois premiers étages réunis (blocs de 8 points en registres) : facteurs 1 et i
        // sans produit, puis les facteurs de l'étage de taille 8.
        let (w8_re, w8_im) = (&self.twiddle_re[..4], &self.twiddle_im[..4]);
        for (re, im) in re.chunks_exact_mut(8).zip(im.chunks_exact_mut(8)) {
            let mut x_re = [0f32; 8];
            let mut x_im = [0f32; 8];
            for base in [0, 4] {
                let (r, m) = (&re[base..base + 4], &im[base..base + 4]);
                let (sum0_re, sum0_im) = (r[0] + r[1], m[0] + m[1]);
                let (diff0_re, diff0_im) = (r[0] - r[1], m[0] - m[1]);
                let (sum1_re, sum1_im) = (r[2] + r[3], m[2] + m[3]);
                let (diff1_re, diff1_im) = (r[2] - r[3], m[2] - m[3]);
                x_re[base] = sum0_re + sum1_re;
                x_im[base] = sum0_im + sum1_im;
                x_re[base + 2] = sum0_re - sum1_re;
                x_im[base + 2] = sum0_im - sum1_im;
                // i·(x + iy) = -y + ix
                x_re[base + 1] = diff0_re - diff1_im;
                x_im[base + 1] = diff0_im + diff1_re;
                x_re[base + 3] = diff0_re + diff1_im;
                x_im[base + 3] = diff0_im - diff1_re;
            }
            for k in 0..4 {
                let (wr, wi) = (w8_re[k], w8_im[k]);
                let (br, bi) = (x_re[k + 4], x_im[k + 4]);
                let tr = br * wr - bi * wi;
                let ti = br * wi + bi * wr;
                re[k + 4] = x_re[k] - tr;
                im[k + 4] = x_im[k] - ti;
                re[k] = x_re[k] + tr;
                im[k] = x_im[k] + ti;
            }
        }
        // Étages suivants deux par deux (taille s → 4s), puis un étage simple si besoin.
        let mut size = 8;
        while size * 4 <= length {
            let quarter = size;
            let first_re = &self.twiddle_re[quarter - 4..2 * quarter - 4];
            let first_im = &self.twiddle_im[quarter - 4..2 * quarter - 4];
            let second_re = &self.twiddle_re[2 * quarter - 4..3 * quarter - 4];
            let second_im = &self.twiddle_im[2 * quarter - 4..3 * quarter - 4];
            for (block_re, block_im) in re
                .chunks_exact_mut(4 * quarter)
                .zip(im.chunks_exact_mut(4 * quarter))
            {
                let (a_re, rest) = block_re.split_at_mut(quarter);
                let (b_re, rest) = rest.split_at_mut(quarter);
                let (c_re, d_re) = rest.split_at_mut(quarter);
                let (a_im, rest) = block_im.split_at_mut(quarter);
                let (b_im, rest) = rest.split_at_mut(quarter);
                let (c_im, d_im) = rest.split_at_mut(quarter);
                let (b_re, c_re, d_re) = (&mut b_re[..quarter], &mut c_re[..quarter], &mut d_re[..quarter]);
                let (b_im, c_im, d_im) = (&mut b_im[..quarter], &mut c_im[..quarter], &mut d_im[..quarter]);
                let (a_re, a_im) = (&mut a_re[..quarter], &mut a_im[..quarter]);
                let (first_re, first_im) = (&first_re[..quarter], &first_im[..quarter]);
                let (second_re, second_im) = (&second_re[..quarter], &second_im[..quarter]);
                for k in 0..quarter {
                    let (w1r, w1i, w2r, w2i) = (first_re[k], first_im[k], second_re[k], second_im[k]);
                    // Étage s → 2s : (a, b) et (c, d) par w1.
                    let tbr = b_re[k] * w1r - b_im[k] * w1i;
                    let tbi = b_re[k] * w1i + b_im[k] * w1r;
                    let tdr = d_re[k] * w1r - d_im[k] * w1i;
                    let tdi = d_re[k] * w1i + d_im[k] * w1r;
                    let (a1r, a1i) = (a_re[k] + tbr, a_im[k] + tbi);
                    let (b1r, b1i) = (a_re[k] - tbr, a_im[k] - tbi);
                    let (c1r, c1i) = (c_re[k] + tdr, c_im[k] + tdi);
                    let (d1r, d1i) = (c_re[k] - tdr, c_im[k] - tdi);
                    // Étage 2s → 4s : (a, c) par w2, (b, d) par i·w2.
                    let tcr = c1r * w2r - c1i * w2i;
                    let tci = c1r * w2i + c1i * w2r;
                    let tdr = d1r * w2r - d1i * w2i;
                    let tdi = d1r * w2i + d1i * w2r;
                    a_re[k] = a1r + tcr;
                    a_im[k] = a1i + tci;
                    c_re[k] = a1r - tcr;
                    c_im[k] = a1i - tci;
                    b_re[k] = b1r - tdi;
                    b_im[k] = b1i + tdr;
                    d_re[k] = b1r + tdi;
                    d_im[k] = b1i - tdr;
                }
            }
            size *= 4;
        }
        if size * 2 == length {
            let half = size;
            let twiddle_re = &self.twiddle_re[half - 4..2 * half - 4];
            let twiddle_im = &self.twiddle_im[half - 4..2 * half - 4];
            let (low_re, high_re) = re.split_at_mut(half);
            let (low_im, high_im) = im.split_at_mut(half);
            for k in 0..half {
                let (wr, wi) = (twiddle_re[k], twiddle_im[k]);
                let tr = high_re[k] * wr - high_im[k] * wi;
                let ti = high_re[k] * wi + high_im[k] * wr;
                high_re[k] = low_re[k] - tr;
                high_im[k] = low_im[k] - ti;
                low_re[k] += tr;
                low_im[k] += ti;
            }
        }
    }
}

#[cfg(test)]
#[path = "vorbis_imdct_tests.rs"]
mod tests;
