//! Rééchantillonnage polyphase par sinus cardinal fenêtré (Kaiser).
//!
//! Le rapport des fréquences est réduit en fraction L/M (44 100 → 48 000 : 160/147). Chaque
//! échantillon de sortie k se situe à la position k·M/L de l'entrée : partie entière `i`,
//! phase `p = k·M mod L`. Une table de L phases de `taps` coefficients évite tout calcul de
//! sinus pendant le traitement. En descente de fréquence, la coupure suit la nouvelle
//! fréquence de Nyquist et le filtre s'allonge d'autant. Gain unitaire, retard nul :
//! la sortie k correspond exactement à l'instant k / f_sortie.
//!
//! Trois qualités ([`ResamplerQuality`]) : plus de coefficients et une fenêtre plus raide
//! repoussent l'affaiblissement hors bande ; la plus haute calcule en double précision,
//! le bruit d'arrondi d'un `f32` (environ −140 dB) devenant sinon la limite.

/// Au-delà, les phases sont interpolées dans une table de cette taille.
const MAX_PHASES: usize = 2048;

/// Qualité du rééchantillonnage : longueur du filtre, raideur de la fenêtre, précision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ResamplerQuality {
    /// 64 coefficients : environ 100 dB de rapport signal / erreur, simple précision.
    Fast,
    /// 160 coefficients : environ 135 dB, simple précision.
    #[default]
    High,
    /// 320 coefficients : environ 150 dB (limite des `f32` d'entrée et de sortie), double
    /// précision.
    VeryHigh,
}

impl ResamplerQuality {
    /// (coefficients en montée de fréquence, β de Kaiser, bande passante conservée).
    fn parameters(self) -> (usize, f64, f64) {
        match self {
            Self::Fast => (64, 9.0, 0.94),
            Self::High => (160, 13.0, 0.95),
            Self::VeryHigh => (320, 16.0, 0.95),
        }
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Fonction de Bessel modifiée I0 (série), pour la fenêtre de Kaiser.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..128 {
        term *= half / k as f64;
        let squared = term * term;
        sum += squared;
        if squared < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// Précision de calcul du moteur.
trait Real: Copy + Default + std::ops::Add<Output = Self> + std::ops::Sub<Output = Self> + std::ops::Mul<Output = Self> + std::iter::Sum {
    fn from_f64(value: f64) -> Self;
    fn from_f32(value: f32) -> Self;
    fn to_f32(self) -> f32;
}

impl Real for f32 {
    fn from_f64(value: f64) -> Self {
        value as f32
    }
    fn from_f32(value: f32) -> Self {
        value
    }
    fn to_f32(self) -> f32 {
        self
    }
}

impl Real for f64 {
    fn from_f64(value: f64) -> Self {
        value
    }
    fn from_f32(value: f32) -> Self {
        f64::from(value)
    }
    fn to_f32(self) -> f32 {
        self as f32
    }
}

struct Engine<T> {
    up: u64,
    down: u64,
    taps: usize,
    phases: usize,
    /// `phases + 1` lignes de `taps` coefficients (la dernière sert à l'interpolation).
    filter: Vec<T>,
    /// Historique par canal : `taps / 2 - 1` échantillons de contexte puis l'entrée en attente.
    history: Vec<Vec<T>>,
    /// Numérateur de la position du prochain échantillon de sortie dans l'historique,
    /// en unités de 1/L d'échantillon d'entrée.
    position: u64,
}

impl<T: Real> Engine<T> {
    fn new(input_rate: u32, output_rate: u32, channels: usize, quality: ResamplerQuality) -> Self {
        let (base_taps, beta, passband) = quality.parameters();
        let divisor = gcd(u64::from(input_rate), u64::from(output_rate));
        let up = u64::from(output_rate) / divisor;
        let down = u64::from(input_rate) / divisor;
        let ratio = up as f64 / down as f64;
        let cutoff = ratio.min(1.0) * passband;
        let taps = ((base_taps as f64 / ratio.min(1.0)).ceil() as usize).next_multiple_of(2);
        let phases = (up as usize).min(MAX_PHASES);
        let half = taps as f64 / 2.0;
        let window_norm = bessel_i0(beta);

        let mut filter = vec![T::default(); (phases + 1) * taps];
        let mut values = vec![0f64; taps];
        for phase in 0..=phases {
            let fraction = phase as f64 / phases as f64;
            for (tap, value) in values.iter_mut().enumerate() {
                // Distance (en échantillons d'entrée) entre l'échantillon lu et l'instant visé.
                let distance = tap as f64 - (half - 1.0) - fraction;
                let x = std::f64::consts::PI * cutoff * distance;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
                let relative = distance / half;
                let window = if relative.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - relative * relative).sqrt()) / window_norm };
                *value = sinc * window;
            }
            // Gain continu unitaire pour chaque phase.
            let sum: f64 = values.iter().sum();
            for (target, value) in filter[phase * taps..(phase + 1) * taps].iter_mut().zip(&values) {
                *target = T::from_f64(value / sum);
            }
        }
        Self { up, down, taps, phases, filter, history: vec![vec![T::default(); taps / 2 - 1]; channels], position: 0 }
    }

    fn push(&mut self, input: &[&[f32]]) {
        for (history, plane) in self.history.iter_mut().zip(input) {
            history.extend(plane.iter().map(|&sample| T::from_f32(sample)));
        }
    }

    fn pad(&mut self) {
        let lookahead = self.taps / 2;
        for history in &mut self.history {
            history.resize(history.len() + lookahead, T::default());
        }
    }

    fn produce(&mut self, output: &mut [Vec<f32>]) {
        let available = self.history.first().map_or(0, Vec::len);
        let taps = self.taps;
        loop {
            let index = (self.position / self.up) as usize;
            if index + taps > available {
                break;
            }
            let remainder = self.position % self.up;
            if self.phases as u64 == self.up {
                // Table exacte : une seule ligne de coefficients.
                let row = &self.filter[remainder as usize * taps..(remainder as usize + 1) * taps];
                for (history, target) in self.history.iter().zip(output.iter_mut()) {
                    target.push(dot(row, &history[index..index + taps]).to_f32());
                }
            } else {
                // L très grand : interpolation linéaire entre deux lignes voisines.
                let scaled = remainder as f64 * self.phases as f64 / self.up as f64;
                let phase = scaled.floor() as usize;
                let weight = T::from_f64(scaled - phase as f64);
                let first = &self.filter[phase * taps..(phase + 1) * taps];
                let second = &self.filter[(phase + 1) * taps..(phase + 2) * taps];
                for (history, target) in self.history.iter().zip(output.iter_mut()) {
                    let window = &history[index..index + taps];
                    let a = dot(first, window);
                    let b = dot(second, window);
                    target.push((a + (b - a) * weight).to_f32());
                }
            }
            self.position += self.down;
        }
        // Oublier l'entrée qui ne servira plus, en gardant la position cohérente.
        let consumed = ((self.position / self.up) as usize).min(available);
        if consumed > 0 {
            for history in &mut self.history {
                history.drain(..consumed);
            }
            self.position -= consumed as u64 * self.up;
        }
    }
}

/// Produit scalaire sur 8 accumulateurs indépendants : le compilateur peut vectoriser, et
/// chaque addition n'attend plus la précédente (une somme flottante unique est séquentielle).
#[inline(always)]
fn dot<T: Real>(coefficients: &[T], samples: &[T]) -> T {
    let mut lanes = [T::default(); 8];
    let (coefficient_chunks, coefficient_rest) = coefficients.as_chunks::<8>();
    let (sample_chunks, sample_rest) = samples.as_chunks::<8>();
    for (c, s) in coefficient_chunks.iter().zip(sample_chunks) {
        for lane in 0..8 {
            lanes[lane] = lanes[lane] + c[lane] * s[lane];
        }
    }
    let mut sum: T = lanes.iter().copied().sum();
    for (&c, &s) in coefficient_rest.iter().zip(sample_rest) {
        sum = sum + c * s;
    }
    sum
}

enum Precision {
    Single(Engine<f32>),
    Double(Engine<f64>),
}

pub struct AudioResampler {
    engine: Precision,
    input_rate: u32,
    output_rate: u32,
    quality: ResamplerQuality,
}

impl AudioResampler {
    /// Qualité rapide (transcodage historique).
    pub fn new(input_rate: u32, output_rate: u32, channels: usize) -> Self {
        Self::with_quality(input_rate, output_rate, channels, ResamplerQuality::Fast)
    }

    pub fn with_quality(input_rate: u32, output_rate: u32, channels: usize, quality: ResamplerQuality) -> Self {
        let engine = match quality {
            ResamplerQuality::VeryHigh => Precision::Double(Engine::new(input_rate, output_rate, channels, quality)),
            _ => Precision::Single(Engine::new(input_rate, output_rate, channels, quality)),
        };
        Self { engine, input_rate, output_rate, quality }
    }

    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub fn quality(&self) -> ResamplerQuality {
        self.quality
    }

    /// Retard introduit, en échantillons d'entrée : la moitié du filtre (compensé, la sortie
    /// reste alignée ; sert à savoir combien d'entrée précède la première sortie).
    pub fn latency(&self) -> usize {
        match &self.engine {
            Precision::Single(engine) => engine.taps / 2,
            Precision::Double(engine) => engine.taps / 2,
        }
    }

    /// Ajoute des échantillons planaires et ajoute à `output` tout ce qui peut être produit.
    pub fn process(&mut self, input: &[&[f32]], output: &mut [Vec<f32>]) {
        match &mut self.engine {
            Precision::Single(engine) => {
                engine.push(input);
                engine.produce(output);
            }
            Precision::Double(engine) => {
                engine.push(input);
                engine.produce(output);
            }
        }
    }

    /// Termine le flux : complète par des zéros pour rendre la fin du signal.
    pub fn flush(&mut self, output: &mut [Vec<f32>]) {
        match &mut self.engine {
            Precision::Single(engine) => {
                engine.pad();
                engine.produce(output);
            }
            Precision::Double(engine) => {
                engine.pad();
                engine.produce(output);
            }
        }
    }
}

#[cfg(test)]
#[path = "audio_resampler_tests.rs"]
mod tests;
