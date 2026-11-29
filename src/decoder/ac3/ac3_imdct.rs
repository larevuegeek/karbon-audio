//! Transformée inverse AC-3 (A/52 § 6.9.4) : IMDCT de 512 échantillons (blksw = 0) ou deux
//! transformées de 256 entrelacées (blksw = 1), puis fenêtrage et recouvrement-addition.
//! Bloc long : IMDCT standard (phase N/4 + 1/2), ramenée à la DCT-IV de 256 points de l'AAC
//! (FFT complexe de 128 points vectorisée), dépliée puis fenêtrée. Blocs courts (rares) :
//! étapes de la norme, FFT inverse de 64 points en base 2.

use crate::decoder::aac::aac_imdct::{DctBuffers, Imdct};
use std::f64::consts::PI;

/// FFT complexe inverse de taille fixe (puissance de 2) : z[n] = Σ Z[k]·e^{+2iπkn/M}.
struct InverseFft {
    size: usize,
    reversed: Vec<u16>,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl InverseFft {
    fn new(size: usize) -> Self {
        let bits = size.trailing_zeros();
        let reversed = (0..size)
            .map(|index| ((index as u32).reverse_bits() >> (32 - bits)) as u16)
            .collect();
        let angle = |index: usize| 2.0 * PI * index as f64 / size as f64;
        Self {
            size,
            reversed,
            cos: (0..size / 2).map(|index| angle(index).cos() as f32).collect(),
            sin: (0..size / 2).map(|index| angle(index).sin() as f32).collect(),
        }
    }

    fn transform(&self, re: &mut [f32], im: &mut [f32]) {
        let size = self.size;
        let (re, im) = (&mut re[..size], &mut im[..size]);
        for index in 0..size {
            let other = usize::from(self.reversed[index]);
            if other > index {
                re.swap(index, other);
                im.swap(index, other);
            }
        }
        let mut half = 1;
        while half < size {
            let step = size / (2 * half);
            for start in (0..size).step_by(2 * half) {
                for offset in 0..half {
                    let (wr, wi) = (self.cos[offset * step], self.sin[offset * step]);
                    let (a, b) = (start + offset, start + offset + half);
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            half *= 2;
        }
    }
}

pub(super) struct Ac3Imdct {
    /// DCT-IV de 256 points, mise à l'échelle -2 (signe de la norme et facteur 2 du
    /// recouvrement compris).
    dct: Imdct,
    dct_buffers: DctBuffers,
    unfolded: [f32; 256],
    /// Première moitié de la fenêtre de 512 points (tableau 6.33).
    window: [f32; 256],
    /// xcos2/xsin2 des transformées courtes (64 valeurs).
    cos2: [f32; 64],
    sin2: [f32; 64],
    fft64: InverseFft,
    re: [f32; 64],
    im: [f32; 64],
    re2: [f32; 64],
    im2: [f32; 64],
    windowed: [f32; 512],
}

impl Ac3Imdct {
    pub(super) fn new() -> Self {
        let n = 512.0;
        let mut imdct = Self {
            dct: Imdct::new(256, -2.0),
            dct_buffers: DctBuffers::new(256),
            unfolded: [0.0; 256],
            window: super::ac3_tables::kbd_window(),
            cos2: [0.0; 64],
            sin2: [0.0; 64],
            fft64: InverseFft::new(64),
            re: [0.0; 64],
            im: [0.0; 64],
            re2: [0.0; 64],
            im2: [0.0; 64],
            windowed: [0.0; 512],
        };
        for k in 0..64 {
            let angle = 2.0 * PI * (8.0 * k as f64 + 1.0) / (4.0 * n);
            imdct.cos2[k] = -angle.cos() as f32;
            imdct.sin2[k] = -angle.sin() as f32;
        }
        imdct
    }

    /// Transforme les 256 coefficients d'un bloc et rend 256 échantillons PCM ; `delay`
    /// conserve la seconde moitié fenêtrée (facteur 2 compris) pour le bloc suivant.
    pub(super) fn transform(
        &mut self,
        coefficients: &[f32; 256],
        short: bool,
        delay: &mut [f32; 256],
        output: &mut [f32],
    ) {
        let output = &mut output[..256];
        if short {
            self.short_blocks(coefficients);
            let x = &self.windowed;
            for ((sample, &current), previous) in output.iter_mut().zip(&x[..256]).zip(delay.iter()) {
                *sample = 2.0 * current + *previous;
            }
            for (target, &value) in delay.iter_mut().zip(&x[256..]) {
                *target = 2.0 * value;
            }
            return;
        }
        // u = -2·DCT-IV(X) ; IMDCT dépliée : x[n] = u[128 + n] (n < 128), -u[383 - n]
        // (n < 384), -u[n - 384] (au-delà).
        let u = &mut self.unfolded;
        self.dct.dct4(coefficients, u, &mut self.dct_buffers);
        let w = &self.window;
        let (first, second) = output.split_at_mut(128);
        for n in 0..128 {
            first[n] = w[n] * u[128 + n] + delay[n];
        }
        for n in 0..128 {
            second[n] = delay[128 + n] - w[128 + n] * u[255 - n];
        }
        for m in 0..128 {
            delay[m] = -w[255 - m] * u[127 - m];
        }
        for m in 0..128 {
            delay[128 + m] = -w[127 - m] * u[m];
        }
    }

    fn short_blocks(&mut self, x: &[f32; 256]) {
        // Coefficients entrelacés : x1[k] = X[2k], x2[k] = X[2k + 1].
        for k in 0..64 {
            let (c, s) = (self.cos2[k], self.sin2[k]);
            let (a, b) = (x[2 * (127 - 2 * k)], x[2 * (2 * k)]);
            self.re[k] = a * c - b * s;
            self.im[k] = b * c + a * s;
            let (a, b) = (x[2 * (127 - 2 * k) + 1], x[2 * (2 * k) + 1]);
            self.re2[k] = a * c - b * s;
            self.im2[k] = b * c + a * s;
        }
        self.fft64.transform(&mut self.re, &mut self.im);
        self.fft64.transform(&mut self.re2, &mut self.im2);
        for n in 0..64 {
            let (c, s) = (self.cos2[n], self.sin2[n]);
            let (zr, zi) = (self.re[n], self.im[n]);
            self.re[n] = zr * c - zi * s;
            self.im[n] = zi * c + zr * s;
            let (zr, zi) = (self.re2[n], self.im2[n]);
            self.re2[n] = zr * c - zi * s;
            self.im2[n] = zi * c + zr * s;
        }
        let (yr1, yi1, yr2, yi2) = (&self.re, &self.im, &self.re2, &self.im2);
        let (w, out) = (&self.window, &mut self.windowed);
        for n in 0..64 {
            out[2 * n] = -yi1[n] * w[2 * n];
            out[2 * n + 1] = yr1[63 - n] * w[2 * n + 1];
            out[128 + 2 * n] = -yr1[n] * w[128 + 2 * n];
            out[128 + 2 * n + 1] = yi1[63 - n] * w[128 + 2 * n + 1];
            out[256 + 2 * n] = -yr2[n] * w[255 - 2 * n];
            out[256 + 2 * n + 1] = yi2[63 - n] * w[254 - 2 * n];
            out[384 + 2 * n] = yi2[n] * w[127 - 2 * n];
            out[384 + 2 * n + 1] = -yr2[63 - n] * w[126 - 2 * n];
        }
    }
}

#[cfg(test)]
#[path = "ac3_imdct_tests.rs"]
mod tests;
