//! MDCT inverse de CELT (RFC 6716, section 4.3.7), organisée comme libopus actuel :
//! rotation d'entrée rangée dans l'ordre de la FFT, FFT de N/4 points, rotation de sortie
//! en place, puis repliement TDAC des `overlap` premiers échantillons avec la queue brute
//! du bloc précédent (déjà présente dans le tampon de sortie). Les rotations utilisent
//! l'angle exact `2π(i + 1/8)/N`.

use super::opus_celt_fft::{CeltFft, Complex};

/// Taille de la MDCT longue (trame de 20 ms) et nombre de tailles (20, 10, 5 et 2,5 ms).
const MDCT_SIZE: usize = 1920;
const SHIFTS: usize = 4;

pub(crate) struct CeltMdct {
    ffts: [CeltFft; SHIFTS],
    /// Par taille : (-sin, cos) de `2π(k + 1/8)/N`.
    trig: [Vec<(f32, f32)>; SHIFTS],
    buffer: Vec<Complex>,
}

impl CeltMdct {
    pub(crate) fn new() -> Self {
        let trig = std::array::from_fn(|shift| {
            let size = MDCT_SIZE >> shift;
            (0..size / 4)
                .map(|k| {
                    let phase = 2.0 * std::f64::consts::PI * (k as f64 + 0.125) / size as f64;
                    ((-phase.sin()) as f32, phase.cos() as f32)
                })
                .collect()
        });
        Self {
            ffts: std::array::from_fn(|shift| CeltFft::new(MDCT_SIZE / 4 >> shift)),
            trig,
            buffer: vec![Complex::default(); MDCT_SIZE / 4],
        }
    }

    /// MDCT inverse de `N/2` coefficients lus avec un pas `stride` dans `input`. Écrit
    /// `N/2` échantillons bruts à partir de `output[overlap/2]`, puis replie les `overlap`
    /// premiers échantillons de `output` (dont la première moitié contient la queue brute
    /// du bloc précédent).
    pub(crate) fn backward(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        window: &[f32],
        shift: usize,
        stride: usize,
    ) {
        let size = MDCT_SIZE >> shift;
        let half = size / 2;
        let quarter = size / 4;
        let overlap = window.len();
        let fft = &self.ffts[shift];
        let trig = &self.trig[shift];
        let buffer = &mut self.buffer[..quarter];

        // Rotation d'entrée, parties réelle et imaginaire échangées (FFT au lieu d'IFFT).
        for (i, &(t0, t1)) in trig.iter().enumerate() {
            let x1 = input[2 * i * stride];
            let x2 = input[(half - 1 - 2 * i) * stride];
            let yr = x2 * t1 + x1 * t0;
            let yi = x1 * t1 - x2 * t0;
            buffer[fft.bitrev(i)] = Complex { re: yi, im: yr };
        }
        fft.transform(buffer);

        // Rotation de sortie et remise en ordre depuis les deux extrémités.
        let out = &mut output[overlap / 2..overlap / 2 + half];
        for (k, (value, &(t0, t1))) in buffer.iter().zip(trig).enumerate() {
            let (re, im) = (value.im, value.re);
            out[2 * k] = re * t1 + im * t0;
            out[half - 1 - 2 * k] = re * t0 - im * t1;
        }

        // Repliement TDAC.
        for i in 0..overlap / 2 {
            let x1 = output[overlap - 1 - i];
            let x2 = output[i];
            let w1 = window[i];
            let w2 = window[overlap - 1 - i];
            output[i] = x2 * w2 - x1 * w1;
            output[overlap - 1 - i] = x2 * w1 + x1 * w2;
        }
    }
}

#[cfg(test)]
#[path = "opus_celt_mdct_tests.rs"]
mod tests;
