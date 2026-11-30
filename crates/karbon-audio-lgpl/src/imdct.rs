//! IMDCT AAC (ISO/IEC 14496-3, 4.6.11.3.1) ramenée à une DCT-IV de M = N/2 points, elle-même
//! calculée par une FFT complexe de M/2 points encadrée de deux rotations.
//!
//! Avec u = DCT-IV(X), la sortie de 2M points se déplie ainsi :
//! x[n] = u[M/2 + n] (n < M/2), -u[3M/2 - 1 - n] (n < 3M/2), -u[n - 3M/2] (sinon).
//! (Copie de `src/decoder/aac/aac_imdct.rs` de karbon-audio, MIT OR Apache-2.0 : ce crate ne dépend pas
//! de karbon-audio. Seules les fonctions utiles au WMA servent.)

#![allow(dead_code)]

use crate::fft::{Fft, Lane, SplitBuffer, rotate_lanes};
use std::f64::consts::PI;

pub(crate) struct Imdct {
    half: usize,
    fft: Fft,
    /// Rotation d'entrée (mise à l'échelle comprise) puis de sortie : exp(-iπ(p + 1/8)/M).
    pre_re: Vec<f32>,
    pre_im: Vec<f32>,
    post_re: Vec<f32>,
    post_im: Vec<f32>,
}

/// Tampons de travail d'une DCT-IV : signaux complexes de M/2 points.
pub(crate) struct DctBuffers {
    data: SplitBuffer,
    scratch: SplitBuffer,
    rotated: SplitBuffer,
}

impl DctBuffers {
    pub(crate) fn new(coefficients: usize) -> Self {
        Self {
            data: SplitBuffer::new(coefficients / 2),
            scratch: SplitBuffer::new(coefficients / 2),
            rotated: SplitBuffer::new(coefficients / 2),
        }
    }
}

impl Imdct {
    /// `coefficients` : M, multiple de 8 ; `scale` multiplie la sortie (2/N de la norme et
    /// normalisation).
    pub(crate) fn new(coefficients: usize, scale: f64) -> Self {
        let half = coefficients / 2;
        let angle = |index: usize| -PI * (index as f64 + 0.125) / coefficients as f64;
        Self {
            half,
            fft: Fft::new(half),
            pre_re: (0..half).map(|index| (scale * angle(index).cos()) as f32).collect(),
            pre_im: (0..half).map(|index| (scale * angle(index).sin()) as f32).collect(),
            post_re: (0..half).map(|index| angle(index).cos() as f32).collect(),
            post_im: (0..half).map(|index| angle(index).sin() as f32).collect(),
        }
    }

    /// DCT-IV mise à l'échelle : `input` et `output` de M valeurs. Rotations par paquets de
    /// quatre (vectorisées).
    pub(crate) fn dct4(&self, input: &[f32], output: &mut [f32], buffers: &mut DctBuffers) {
        let (m, half) = (self.half * 2, self.half);
        let (input, output) = (&input[..m], &mut output[..m]);
        // Entrée complexe X[2p] + i·X[M - 1 - 2p], tournée.
        for p in (0..half).step_by(4) {
            let even = &input[2 * p..2 * p + 8];
            let odd = &input[m - 8 - 2 * p..m - 2 * p];
            let re = Lane([even[0], even[2], even[4], even[6]]);
            let im = Lane([odd[7], odd[5], odd[3], odd[1]]);
            let (re, im) = rotate_lanes(re, im, Lane::load(&self.pre_re, p), Lane::load(&self.pre_im, p));
            re.store(&mut buffers.data.re, p);
            im.store(&mut buffers.data.im, p);
        }
        let (spectrum_re, spectrum_im) = self.fft.transform(&mut buffers.data, &mut buffers.scratch);
        let rotated = &mut buffers.rotated;
        for q in (0..half).step_by(4) {
            let (re, im) = (Lane::load(spectrum_re, q), Lane::load(spectrum_im, q));
            let (re, im) = rotate_lanes(re, im, Lane::load(&self.post_re, q), Lane::load(&self.post_im, q));
            re.store(&mut rotated.re, q);
            im.store(&mut rotated.im, q);
        }
        // u[2q] = Re(y[q]) ; u[2q + 1] = u[M - 1 - 2q'] = -Im(y[q']), q' = M/2 - 1 - q.
        for q in (0..half).step_by(4) {
            let re = &rotated.re[q..q + 4];
            let im = &rotated.im[half - 4 - q..half - q];
            output[2 * q..2 * q + 8]
                .copy_from_slice(&[re[0], -im[3], re[1], -im[2], re[2], -im[1], re[3], -im[0]]);
        }
    }
}

