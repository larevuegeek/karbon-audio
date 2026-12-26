//! DSD multicanal recodé en DSD stéréo, pour un DAC stéréo qui prend le DSD (natif ou DoP).
//!
//! Des bits DSD ne se mélangent pas : la source passe en PCM (176,4 ou 192 kHz), ses canaux
//! sont réduits en stéréo (ITU-R BS.775), puis un modulateur sigma-delta d'ordre 5 la recode
//! au même débit DSD. Le DAC reçoit du DSD, mais plus le flux d'origine : pas bit-perfect.

use super::DsdPcmDecoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};
use crate::dsp::{downmix_stereo, stereo_coefficients};
use crate::resampler::ResamplerQuality;
use std::io;

/// Ordre du modulateur.
const ORDER: usize = 5;
/// Gain maximal de la fonction de transfert du bruit : au-delà, un quantificateur 1 bit
/// d'ordre 5 devient instable (règle de Lee).
const NTF_MAX_GAIN: f64 = 1.5;
/// Amplitude maximale admise en entrée : un 0 dB SACD vaut 0,5.
const INPUT_LIMIT: f64 = 0.6;

#[derive(Clone, Copy)]
struct Complex(f64, f64);

impl Complex {
    fn mul(self, other: Complex) -> Complex {
        Complex(self.0 * other.0 - self.1 * other.1, self.0 * other.1 + self.1 * other.0)
    }

    fn div(self, other: Complex) -> Complex {
        let norm = other.0 * other.0 + other.1 * other.1;
        Complex((self.0 * other.0 + self.1 * other.1) / norm, (self.1 * other.0 - self.0 * other.1) / norm)
    }
}

/// Dénominateur (unitaire) d'un Butterworth numérique d'ordre `ORDER`, coupure `cutoff`
/// (fraction de la fréquence d'échantillonnage), par transformation bilinéaire.
fn butterworth_denominator(cutoff: f64) -> [f64; ORDER + 1] {
    let warped = (std::f64::consts::PI * cutoff).tan();
    let mut poly = vec![Complex(1.0, 0.0)];
    for k in 0..ORDER {
        let angle = std::f64::consts::PI * (2 * k + ORDER + 1) as f64 / (2 * ORDER) as f64;
        let pole = Complex(warped * angle.cos(), warped * angle.sin());
        let z = Complex(1.0 + pole.0, pole.1).div(Complex(1.0 - pole.0, -pole.1));
        // Polynôme en z⁻¹ multiplié par (1 − z·z⁻¹).
        let mut next = vec![Complex(0.0, 0.0); poly.len() + 1];
        for (index, coefficient) in poly.iter().enumerate() {
            next[index].0 += coefficient.0;
            next[index].1 += coefficient.1;
            let product = coefficient.mul(z);
            next[index + 1].0 -= product.0;
            next[index + 1].1 -= product.1;
        }
        poly = next;
    }
    let mut denominator = [0.0; ORDER + 1];
    for (value, coefficient) in denominator.iter_mut().zip(&poly) {
        *value = coefficient.0;
    }
    denominator
}

/// Gain d'un filtre (numérateur, dénominateur en z⁻¹) à la fréquence de Nyquist.
fn gain_at_nyquist(numerator: &[f64; ORDER + 1], denominator: &[f64; ORDER + 1]) -> f64 {
    let alternate = |coefficients: &[f64; ORDER + 1]| coefficients.iter().enumerate().map(|(k, c)| if k % 2 == 0 { *c } else { -*c }).sum::<f64>();
    (alternate(numerator) / alternate(denominator)).abs()
}

/// Fonction de transfert du bruit : zéros au continu, pôles de Butterworth, gain maximal
/// (à Nyquist) réglé à `NTF_MAX_GAIN`. Rend (numérateur, dénominateur).
fn design_ntf() -> ([f64; ORDER + 1], [f64; ORDER + 1]) {
    let mut numerator = [0.0; ORDER + 1];
    for (k, coefficient) in numerator.iter_mut().enumerate() {
        let binomial = (0..k).fold(1.0, |product, i| product * (ORDER - i) as f64 / (i + 1) as f64);
        *coefficient = if k % 2 == 0 { binomial } else { -binomial };
    }
    let (mut low, mut high) = (1e-5, 0.24);
    for _ in 0..80 {
        let middle = (low + high) / 2.0;
        if gain_at_nyquist(&numerator, &butterworth_denominator(middle)) > NTF_MAX_GAIN {
            high = middle;
        } else {
            low = middle;
        }
    }
    (numerator, butterworth_denominator(low))
}

/// Modulateur sigma-delta 1 bit, à rétroaction d'erreur : y = x + NTF·e.
#[derive(Clone)]
struct SigmaDelta {
    /// Coefficients de NTF − 1 : numérateur (n − d) et dénominateur d, d'indice 1 à ORDER.
    feed: [f64; ORDER],
    back: [f64; ORDER],
    errors: [f64; ORDER],
    filtered: [f64; ORDER],
    seed: u32,
}

impl SigmaDelta {
    fn new(numerator: &[f64; ORDER + 1], denominator: &[f64; ORDER + 1], seed: u32) -> Self {
        let mut feed = [0.0; ORDER];
        let mut back = [0.0; ORDER];
        for k in 0..ORDER {
            feed[k] = numerator[k + 1] - denominator[k + 1];
            back[k] = denominator[k + 1];
        }
        Self { feed, back, errors: [0.0; ORDER], filtered: [0.0; ORDER], seed }
    }

    fn reset(&mut self) {
        self.errors = [0.0; ORDER];
        self.filtered = [0.0; ORDER];
    }

    /// Un échantillon d'entrée (pleine échelle ±1) : le bit de sortie.
    #[inline]
    fn step(&mut self, input: f64) -> bool {
        // Termes anciens d'abord : seul le dernier attend le bit précédent
        let mut shaped = 0.0;
        for k in (0..ORDER).rev() {
            shaped += self.feed[k] * self.errors[k] - self.back[k] * self.filtered[k];
        }
        // Infime bruit de fond : évite les sifflements d'un signal parfaitement constant
        self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let dither = (f64::from(self.seed >> 8) / f64::from(1u32 << 24) - 0.5) * 1e-5;
        let value = input + shaped + dither;
        let bit = value >= 0.0;
        let error = if bit { 1.0 } else { -1.0 } - value;
        // Garde-fou : un modulateur d'ordre 5 emballé ne revient pas seul
        if !error.is_finite() || error.abs() > 8.0 {
            self.reset();
            return bit;
        }
        self.errors.copy_within(0..ORDER - 1, 1);
        self.errors[0] = error;
        self.filtered.copy_within(0..ORDER - 1, 1);
        self.filtered[0] = shaped;
        bit
    }
}

/// Un canal PCM interpolé linéairement jusqu'au débit DSD (`factor` bits par échantillon),
/// modulé, ajouté à `out` en octets MSB-first.
fn modulate(modulator: &mut SigmaDelta, previous: &mut f64, samples: &[f32], factor: usize, out: &mut Vec<u8>) {
    let scale = 1.0 / factor as f64;
    for &sample in samples {
        let target = f64::from(sample).clamp(-INPUT_LIMIT, INPUT_LIMIT);
        let step = (target - *previous) * scale;
        let mut value = *previous;
        for _ in 0..factor / 8 {
            let mut byte = 0u8;
            for bit in 0..8 {
                value += step;
                if modulator.step(value) {
                    byte |= 0x80 >> bit;
                }
            }
            out.push(byte);
        }
        *previous = target;
    }
}

/// Décodeur DSD multicanal rendu en DSD stéréo, au même débit.
pub struct DsdStereoRemodulator {
    pcm: DsdPcmDecoder,
    spec: AudioSpec,
    /// Bits DSD par échantillon PCM intermédiaire.
    factor: usize,
    coefficients: Vec<(f32, f32)>,
    mixed: [Vec<f32>; 2],
    modulators: [SigmaDelta; 2],
    /// Dernier échantillon PCM de chaque canal, pour l'interpolation.
    previous: [f64; 2],
    planes: [Vec<u8>; 2],
}

impl DsdStereoRemodulator {
    /// `inner` : source DSD de plus de deux canaux.
    pub fn new(inner: Box<dyn AudioDecoder>) -> io::Result<Self> {
        Self::with_quality(inner, ResamplerQuality::High)
    }

    /// Même recodage, le passage intermédiaire en PCM fait à la qualité voulue.
    pub fn with_quality(inner: Box<dyn AudioDecoder>, quality: ResamplerQuality) -> io::Result<Self> {
        let source = inner.spec();
        if source.format != SampleFormat::Dsd || source.channels <= 2 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Recodage en DSD stéréo : source DSD multicanal attendue"));
        }
        let pcm_rate = if source.sample_rate.is_multiple_of(352_800) { 176_400 } else { 192_000 };
        let factor = (source.sample_rate / pcm_rate) as usize;
        if factor == 0 || !factor.is_multiple_of(8) || !source.sample_rate.is_multiple_of(pcm_rate) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Fréquence DSD non prise en charge"));
        }
        let pcm = DsdPcmDecoder::with_quality(inner, pcm_rate, quality)?;
        let (numerator, denominator) = design_ntf();
        Ok(Self {
            pcm,
            spec: AudioSpec { channels: 2, ..source },
            factor,
            coefficients: stereo_coefficients(usize::from(source.channels)),
            mixed: [Vec::new(), Vec::new()],
            modulators: [SigmaDelta::new(&numerator, &denominator, 1), SigmaDelta::new(&numerator, &denominator, 2)],
            previous: [0.0; 2],
            planes: [Vec::new(), Vec::new()],
        })
    }

    /// Filtres et modulateurs repartis de zéro, sans déplacer la source.
    pub(crate) fn reset(&mut self) -> io::Result<()> {
        self.modulators.iter_mut().for_each(SigmaDelta::reset);
        self.previous = [0.0; 2];
        self.pcm.reset()
    }

    /// Le décodeur DSD d'origine (sa position est celle atteinte).
    pub fn into_inner(self) -> Box<dyn AudioDecoder> {
        self.pcm.into_inner()
    }
}

impl AudioDecoder for DsdStereoRemodulator {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.pcm.total_frames().map(|frames| frames * self.factor as u64)
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.pcm.estimated_total_frames().map(|frames| frames * self.factor as u64)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let Some(block) = self.pcm.next_block()? else { return Ok(None) };
        let AudioPlanes::Float(planes) = block.planes else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Bloc PCM flottant attendu"));
        };
        downmix_stereo(planes, block.frames, &self.coefficients, &mut self.mixed);
        let [left, right] = &mut self.modulators;
        let [previous_left, previous_right] = &mut self.previous;
        let [out_left, out_right] = &mut self.planes;
        out_left.clear();
        out_right.clear();
        modulate(left, previous_left, &self.mixed[0], self.factor, out_left);
        modulate(right, previous_right, &self.mixed[1], self.factor, out_right);
        Ok(Some(AudioBlock { spec: self.spec, frames: out_left.len() * 8, planes: AudioPlanes::Dsd(&self.planes) }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let factor = self.factor as u64;
        let reached = self.pcm.seek(frame / factor)?;
        self.reset()?;
        Ok(reached * factor)
    }
}

#[cfg(test)]
#[path = "dsd_stereo_remodulator_tests.rs"]
pub(crate) mod tests;
