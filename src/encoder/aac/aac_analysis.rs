//! Banc de filtres d'analyse AAC : fenêtres sinus (longue, début, huit courtes, fin) puis
//! MDCT directe, transposée de l'IMDCT du décodeur (même DCT-IV, repli inverse du
//! dépliage). Et le détecteur d'attaques qui choisit les fenêtres courtes.

use crate::decoder::aac::aac_imdct::{DctBuffers, Imdct};
use std::f64::consts::PI;

/// Échantillons par trame et par fenêtre courte.
pub(super) const FRAME: usize = 1024;
pub(super) const SHORT: usize = 128;

/// Début de la première fenêtre courte dans les 2048 points d'une trame.
const SHORT_START: usize = 448;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowSequence {
    OnlyLong = 0,
    LongStart = 1,
    EightShort = 2,
    LongStop = 3,
}

impl WindowSequence {
    /// Séquence de la trame, d'après la précédente et le besoin de fenêtres courtes de
    /// cette trame et de la suivante (une trame longue ne passe aux courtes que par une
    /// fenêtre de début, et en revient par une fenêtre de fin).
    pub(super) fn next(self, short_now: bool, short_next: bool) -> Self {
        match self {
            Self::OnlyLong | Self::LongStop => {
                if short_next {
                    Self::LongStart
                } else {
                    Self::OnlyLong
                }
            }
            Self::LongStart => Self::EightShort,
            Self::EightShort => {
                if short_now || short_next {
                    Self::EightShort
                } else {
                    Self::LongStop
                }
            }
        }
    }

    pub(super) fn is_short(self) -> bool {
        self == Self::EightShort
    }
}

fn sine_rise(length: usize) -> Vec<f32> {
    (0..length).map(|n| (PI * (n as f64 + 0.5) / (2 * length) as f64).sin() as f32).collect()
}

pub(super) struct Analysis {
    long: Imdct,
    short: Imdct,
    long_buffers: DctBuffers,
    short_buffers: DctBuffers,
    long_rise: Vec<f32>,
    short_rise: Vec<f32>,
    windowed: Vec<f32>,
    folded: Vec<f32>,
}

impl Analysis {
    pub(super) fn new() -> Self {
        // X = 2 · DCT-IV du signal replié (forme directe de la norme), sur l'échelle entière
        // 16 bits qu'attend le décodeur (qui divise par 2^15 en sortie).
        let scale = 2.0 * 32768.0;
        Self {
            long: Imdct::new(FRAME, scale),
            short: Imdct::new(SHORT, scale),
            long_buffers: DctBuffers::new(FRAME),
            short_buffers: DctBuffers::new(SHORT),
            long_rise: sine_rise(FRAME),
            short_rise: sine_rise(SHORT),
            windowed: vec![0.0; 2 * FRAME],
            folded: vec![0.0; FRAME],
        }
    }

    /// Spectre d'une trame : `samples` en contient 2048 (trame précédente puis courante),
    /// `out` reçoit 1024 coefficients (huit fenêtres de 128 à la suite en séquence courte).
    pub(super) fn transform(&mut self, sequence: WindowSequence, samples: &[f32], out: &mut [f32]) {
        if sequence.is_short() {
            for window in 0..8 {
                let start = SHORT_START + window * SHORT;
                for n in 0..SHORT {
                    self.windowed[n] = samples[start + n] * self.short_rise[n];
                    self.windowed[SHORT + n] = samples[start + SHORT + n] * self.short_rise[SHORT - 1 - n];
                }
                fold(&self.windowed[..2 * SHORT], &mut self.folded[..SHORT]);
                self.short.dct4(&self.folded[..SHORT], &mut out[window * SHORT..(window + 1) * SHORT], &mut self.short_buffers);
            }
            return;
        }

        for n in 0..FRAME {
            let rise = match sequence {
                WindowSequence::LongStop => stop_rise(n, &self.short_rise),
                _ => self.long_rise[n],
            };
            let fall = match sequence {
                WindowSequence::LongStart => stop_rise(FRAME - 1 - n, &self.short_rise),
                _ => self.long_rise[FRAME - 1 - n],
            };
            self.windowed[n] = samples[n] * rise;
            self.windowed[FRAME + n] = samples[FRAME + n] * fall;
        }
        fold(&self.windowed, &mut self.folded);
        self.long.dct4(&self.folded, &mut out[..FRAME], &mut self.long_buffers);
    }
}

/// Montée d'une fenêtre de fin : zéros, montée courte, uns (la descente d'une fenêtre de
/// début en est le miroir).
fn stop_rise(n: usize, short_rise: &[f32]) -> f32 {
    if n < SHORT_START {
        0.0
    } else if n < SHORT_START + SHORT {
        short_rise[n - SHORT_START]
    } else {
        1.0
    }
}

/// Repli de 2M points en M (transposé du dépliage de l'IMDCT) :
/// u[j] = -x[3M/2 - 1 - j] - x[3M/2 + j] (j < M/2), x[j - M/2] - x[3M/2 - 1 - j] sinon.
fn fold(x: &[f32], u: &mut [f32]) {
    let m = u.len();
    let h = m / 2;
    for j in 0..h {
        u[j] = -x[3 * h - 1 - j] - x[3 * h + j];
    }
    for j in h..m {
        u[j] = x[j - h] - x[3 * h - 1 - j];
    }
}

/// Une attaque dans la zone couverte par les fenêtres courtes d'une trame (2048 points) :
/// l'énergie d'un bloc de 128 points (signal dérivé, sans les graves) dépasse dix fois
/// celle des trois blocs précédents.
pub(super) fn has_attack(samples: &[f32]) -> bool {
    const BLOCKS: usize = 2 * FRAME / SHORT;
    let mut energies = [0.0f32; BLOCKS];
    let mut previous = samples[0];
    for (block, energy) in energies.iter_mut().enumerate() {
        for &sample in &samples[block * SHORT..(block + 1) * SHORT] {
            let derived = sample - previous;
            previous = sample;
            *energy += derived * derived;
        }
    }
    // Blocs 4 à 12 : de 512 à 1664, la zone des huit fenêtres courtes (448 à 1600).
    (4..13).any(|block| {
        let before = (energies[block - 1] + energies[block - 2] + energies[block - 3]) / 3.0;
        energies[block] > 1e-3 && energies[block] > 10.0 * before
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_pass_through_start_and_stop_windows() {
        use WindowSequence::*;
        assert_eq!(OnlyLong.next(false, true), LongStart);
        assert_eq!(LongStart.next(true, false), EightShort);
        assert_eq!(EightShort.next(false, true), EightShort);
        assert_eq!(EightShort.next(false, false), LongStop);
        assert_eq!(LongStop.next(false, false), OnlyLong);
    }

    #[test]
    fn a_click_after_silence_is_an_attack() {
        let mut samples = vec![0.0f32; 2 * FRAME];
        assert!(!has_attack(&samples));
        samples[1000] = 0.8;
        assert!(has_attack(&samples));

        let steady: Vec<f32> = (0..2 * FRAME).map(|n| (n as f32 * 0.05).sin() * 0.5).collect();
        assert!(!has_attack(&steady));
    }
}
