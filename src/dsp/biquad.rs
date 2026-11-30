//! Filtre biquadratique (deux pôles, deux zéros) en double précision.
//!
//! Coefficients d'après le « Audio EQ Cookbook » de Robert Bristow-Johnson (formules
//! publiques, reprises par la W3C pour Web Audio). Calcul en f64 et forme directe transposée
//! II : en f32, un filtre grave à 192 kHz et plus perd sa précision (pôles collés à 1).

use std::f64::consts::PI;

/// Forme d'un filtre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EqFilter {
    /// Cloche autour de la fréquence (gain, Q).
    #[default]
    Peak,
    /// Plateau sous la fréquence (gain, Q ; la fréquence est le milieu de la pente).
    LowShelf,
    /// Plateau au-dessus de la fréquence.
    HighShelf,
    /// Passe-bas 12 dB/octave (Q 0,707 : Butterworth).
    LowPass,
    /// Passe-haut 12 dB/octave.
    HighPass,
    /// Passe-bande, 0 dB au centre.
    BandPass,
    /// Coupe-bande.
    Notch,
    /// Passe-tout : phase seule.
    AllPass,
    /// Gain plat (préampli d'un canal) ; ni fréquence ni Q.
    Gain,
}

impl EqFilter {
    /// Le gain de la bande compte pour ce filtre.
    pub fn uses_gain(self) -> bool {
        matches!(self, Self::Peak | Self::LowShelf | Self::HighShelf | Self::Gain)
    }
}

/// Coefficients normalisés (a0 = 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Biquad {
    pub const IDENTITY: Self = Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// Filtre `filter` à `frequency` Hz pour une fréquence d'échantillonnage `sample_rate`.
    /// La fréquence est bornée sous Nyquist ; `None` pour [`EqFilter::Gain`] (pas de filtre).
    pub fn design(filter: EqFilter, frequency: f64, gain_db: f64, q: f64, sample_rate: u32) -> Option<Self> {
        if filter == EqFilter::Gain {
            return None;
        }
        let rate = f64::from(sample_rate.max(1));
        let frequency = frequency.clamp(1.0, rate * 0.49);
        let q = if q.is_finite() && q > 0.0 { q } else { std::f64::consts::FRAC_1_SQRT_2 };
        let w0 = 2.0 * PI * frequency / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a = 10f64.powf(gain_db / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match filter {
            EqFilter::Peak => (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a),
            EqFilter::LowShelf => {
                let root = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + root),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - root),
                    (a + 1.0) + (a - 1.0) * cos + root,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - root,
                )
            }
            EqFilter::HighShelf => {
                let root = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + root),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - root),
                    (a + 1.0) - (a - 1.0) * cos + root,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - root,
                )
            }
            EqFilter::LowPass => ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            EqFilter::HighPass => ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            EqFilter::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            EqFilter::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            EqFilter::AllPass => (1.0 - alpha, -2.0 * cos, 1.0 + alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            EqFilter::Gain => unreachable!(),
        };
        Some(Self { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 })
    }

    /// Module de la réponse à `frequency` Hz (1 : inchangé).
    pub fn magnitude(&self, frequency: f64, sample_rate: u32) -> f64 {
        let w = 2.0 * PI * frequency / f64::from(sample_rate.max(1));
        // H(z) en z = e^{jw} : polynômes en z⁻¹.
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let (nr, ni) = (self.b0 + self.b1 * c1 + self.b2 * c2, -(self.b1 * s1 + self.b2 * s2));
        let (dr, di) = (1.0 + self.a1 * c1 + self.a2 * c2, -(self.a1 * s1 + self.a2 * s2));
        ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()
    }
}

/// Mémoire d'un filtre (forme directe transposée II).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline]
    pub fn process(&mut self, filter: &Biquad, input: f64) -> f64 {
        let output = filter.b0 * input + self.z1;
        self.z1 = filter.b1 * input - filter.a1 * output + self.z2;
        self.z2 = filter.b2 * input - filter.a2 * output;
        output
    }

    /// Remet à zéro une mémoire devenue infime : sur un silence, les valeurs dénormalisées
    /// ralentiraient fortement le calcul.
    #[inline]
    pub fn flush_denormals(&mut self) {
        if self.z1.abs() < 1e-30 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-30 {
            self.z2 = 0.0;
        }
    }
}
