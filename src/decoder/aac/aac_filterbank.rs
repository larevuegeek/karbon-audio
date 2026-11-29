//! Banc de filtres de synthèse (ISO/IEC 14496-3, 4.6.11) : IMDCT, fenêtres sinus et KBD,
//! séquences longue, début, huit courtes et fin, puis recouvrement-addition avec la trame
//! précédente. Les demi-fenêtres composées (début, fin) sont précalculées : une seule boucle
//! par moitié de trame.

use super::aac_imdct::{DctBuffers, Imdct};
use std::f64::consts::PI;
use std::sync::OnceLock;

pub(crate) const ONLY_LONG: u8 = 0;
pub(crate) const LONG_START: u8 = 1;
pub(crate) const EIGHT_SHORT: u8 = 2;
pub(crate) const LONG_STOP: u8 = 3;

/// Demi-fenêtres d'une forme (sinus ou KBD) pour une longueur de trame.
struct Shape {
    /// Montée longue, montée de fin (0, montée courte, 1), descente longue, descente de début.
    long_rise: Vec<f32>,
    stop_rise: Vec<f32>,
    long_fall: Vec<f32>,
    start_fall: Vec<f32>,
    short_rise: Vec<f32>,
    short_fall: Vec<f32>,
}

pub(crate) struct Filterbank {
    frame_length: usize,
    short_length: usize,
    long: Imdct,
    short: Imdct,
    /// Index 0 : sinus, 1 : KBD.
    shapes: [Shape; 2],
}

/// Tampons de travail d'un décodeur.
pub(crate) struct SynthesisBuffers {
    dct: Vec<f32>,
    transform: DctBuffers,
    shorts: Vec<f32>,
}

impl SynthesisBuffers {
    pub(crate) fn new(frame_length: usize) -> Self {
        Self {
            dct: vec![0.0; frame_length],
            transform: DctBuffers::new(frame_length),
            shorts: vec![0.0; 2 * frame_length],
        }
    }
}

fn sine_rise(length: usize) -> Vec<f32> {
    (0..length)
        .map(|n| (PI * (n as f64 + 0.5) / (2 * length) as f64).sin() as f32)
        .collect()
}

/// Fenêtre de Kaiser-Bessel dérivée (4.6.11.3.2), demi-fenêtre montante de `length` points.
fn kbd_rise(length: usize, alpha: f64) -> Vec<f32> {
    let bessel_i0 = |x: f64| {
        let (mut sum, mut term, quarter) = (1.0, 1.0, x * x / 4.0);
        for k in 1..64 {
            term *= quarter / (k * k) as f64;
            sum += term;
        }
        sum
    };
    let half = length as f64 / 2.0;
    let kernel: Vec<f64> = (0..=length)
        .map(|n| {
            let ratio = (n as f64 - half) / half;
            bessel_i0(PI * alpha * (1.0 - ratio * ratio).max(0.0).sqrt())
        })
        .collect();
    let total: f64 = kernel.iter().sum();
    let mut cumulative = 0.0;
    kernel[..length]
        .iter()
        .map(|&value| {
            cumulative += value;
            (cumulative / total).sqrt() as f32
        })
        .collect()
}

impl Shape {
    fn new(long_rise: Vec<f32>, short_rise: Vec<f32>) -> Self {
        let length = long_rise.len();
        let short = short_rise.len();
        let edge = (length - short) / 2;
        let mut stop_rise = vec![0.0; length];
        stop_rise[edge..edge + short].copy_from_slice(&short_rise);
        stop_rise[edge + short..].fill(1.0);
        let short_fall: Vec<f32> = short_rise.iter().rev().copied().collect();
        let mut start_fall = vec![1.0; length];
        start_fall[edge..edge + short].copy_from_slice(&short_fall);
        start_fall[edge + short..].fill(0.0);
        Self {
            long_fall: long_rise.iter().rev().copied().collect(),
            long_rise,
            stop_rise,
            start_fall,
            short_rise,
            short_fall,
        }
    }
}

pub(crate) fn filterbank(frame_length: usize) -> &'static Filterbank {
    static LONG_1024: OnceLock<Filterbank> = OnceLock::new();
    static LONG_960: OnceLock<Filterbank> = OnceLock::new();
    let cell = if frame_length == 960 { &LONG_960 } else { &LONG_1024 };
    cell.get_or_init(|| Filterbank::new(if frame_length == 960 { 960 } else { 1024 }))
}

/// Déplie la DCT-IV `u` (M points) en 2M points fenêtrés : `first` reçoit la première moitié
/// multipliée par `rise` et ajoutée, `second` la seconde moitié multipliée par `fall`.
#[inline(always)]
fn unfold_first(u: &[f32], rise: &[f32], target: &mut [f32]) {
    let m = u.len();
    let h = m / 2;
    let (low, high) = target[..m].split_at_mut(h);
    for ((out, &value), &window) in low.iter_mut().zip(&u[h..]).zip(&rise[..h]) {
        *out += value * window;
    }
    for ((out, &value), &window) in high.iter_mut().zip(u[h..].iter().rev()).zip(&rise[h..]) {
        *out -= value * window;
    }
}

#[inline(always)]
fn unfold_second(u: &[f32], fall: &[f32], target: &mut [f32]) {
    let m = u.len();
    let h = m / 2;
    let (low, high) = target[..m].split_at_mut(h);
    for ((out, &value), &window) in low.iter_mut().zip(u[..h].iter().rev()).zip(&fall[..h]) {
        *out = -value * window;
    }
    for ((out, &value), &window) in high.iter_mut().zip(&u[..h]).zip(&fall[h..]) {
        *out = -value * window;
    }
}

impl Filterbank {
    fn new(frame_length: usize) -> Self {
        let short_length = frame_length / 8;
        // 2/N de la norme, puis sortie flottante normalisée sur 2^15.
        let scale = |coefficients: usize| 1.0 / (coefficients as f64 * 32768.0);
        Self {
            frame_length,
            short_length,
            long: Imdct::new(frame_length, scale(frame_length)),
            short: Imdct::new(short_length, scale(short_length)),
            shapes: [
                Shape::new(sine_rise(frame_length), sine_rise(short_length)),
                Shape::new(kbd_rise(frame_length, 4.0), kbd_rise(short_length, 6.0)),
            ],
        }
    }

    /// Synthétise une trame : `overlap` porte la seconde moitié fenêtrée de la trame précédente.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn synthesize(
        &self,
        coefficients: &[f32],
        sequence: u8,
        shape: bool,
        previous_shape: bool,
        overlap: &mut [f32],
        output: &mut [f32],
        buffers: &mut SynthesisBuffers,
    ) {
        let m = self.frame_length;
        let current = &self.shapes[usize::from(shape)];
        let previous = &self.shapes[usize::from(previous_shape)];
        let (output, overlap) = (&mut output[..m], &mut overlap[..m]);
        if sequence != EIGHT_SHORT {
            let u = &mut buffers.dct[..m];
            self.long.dct4(&coefficients[..m], u, &mut buffers.transform);
            let rise = if sequence == LONG_STOP { &previous.stop_rise } else { &previous.long_rise };
            let fall = if sequence == LONG_START { &current.start_fall } else { &current.long_fall };
            output.copy_from_slice(overlap);
            unfold_first(u, rise, output);
            unfold_second(u, fall, overlap);
            return;
        }

        let short = self.short_length;
        let edge = (m - short) / 2;
        let shorts = &mut buffers.shorts[..2 * m];
        shorts[edge..edge + 9 * short].fill(0.0);
        let u = &mut buffers.dct[..short];
        for window in 0..8 {
            self.short.dct4(
                &coefficients[window * short..(window + 1) * short],
                u,
                &mut buffers.transform,
            );
            let rise = if window == 0 { &previous.short_rise } else { &current.short_rise };
            let start = edge + window * short;
            unfold_first(u, rise, &mut shorts[start..start + short]);
            // La seconde moitié s'ajoute à la première moitié de la fenêtre suivante.
            let h = short / 2;
            let tail = &mut shorts[start + short..start + 2 * short];
            let fall = &current.short_fall;
            for (index, out) in tail.iter_mut().enumerate() {
                let value = if index < h { u[h - 1 - index] } else { u[index - h] };
                *out -= value * fall[index];
            }
        }
        for ((out, &previous), &value) in output.iter_mut().zip(overlap.iter()).zip(&shorts[..m]) {
            *out = previous + value;
        }
        // Hors de [edge, edge + 9 × courte), le tampon n'est jamais écrit : il reste nul.
        overlap.copy_from_slice(&shorts[m..]);
    }
}

#[cfg(test)]
#[path = "aac_filterbank_tests.rs"]
mod tests;
