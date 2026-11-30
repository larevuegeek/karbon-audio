//! Égaliseur construit pour une fréquence d'échantillonnage et un nombre de canaux : une
//! chaîne de biquads par canal, le préampli (manuel et automatique) en tête.
//!
//! Le préampli automatique mesure le maximum de la courbe (tous canaux) sur une grille
//! logarithmique affinée autour du meilleur point, et retire ce qui dépasse 0 dB : une
//! sinusoïde à pleine échelle ressort au plus à pleine échelle. Le même gain est appliqué à
//! tous les canaux pour garder la balance.

use super::biquad::{Biquad, BiquadState, EqFilter};
use super::equalizer_settings::EqualizerSettings;

struct Chain {
    filters: Vec<Biquad>,
    states: Vec<BiquadState>,
    /// Gains plats du canal (bandes `Gain`), en linéaire, sans le préampli.
    band_gain: f64,
}

impl Chain {
    fn magnitude(&self, frequency: f64, sample_rate: u32) -> f64 {
        self.filters.iter().map(|filter| filter.magnitude(frequency, sample_rate)).product::<f64>() * self.band_gain
    }
}

pub struct Equalizer {
    sample_rate: u32,
    chains: Vec<Chain>,
    /// Préampli appliqué (manuel et automatique), en dB.
    preamp_db: f64,
    preamp: f64,
    neutral: bool,
}

impl Equalizer {
    pub fn new(settings: &EqualizerSettings, sample_rate: u32, channels: usize) -> Self {
        let channels = channels.max(1);
        let chains: Vec<Chain> = (0..channels)
            .map(|channel| {
                let bands = settings.bands.iter().filter(|band| band.applies_to(channel) && !band.is_neutral());
                let mut filters = Vec::new();
                let mut band_gain = 1.0;
                for band in bands {
                    match Biquad::design(band.filter, f64::from(band.frequency), f64::from(band.gain_db), f64::from(band.q), sample_rate) {
                        Some(filter) => filters.push(filter),
                        None => band_gain *= 10f64.powf(f64::from(band.gain_db) / 20.0),
                    }
                }
                Chain { states: vec![BiquadState::default(); filters.len()], filters, band_gain }
            })
            .collect();
        let manual = f64::from(settings.preamp_db);
        let preamp_db = if settings.auto_preamp {
            let peak = chains.iter().map(|chain| peak_db(chain, &settings.bands, sample_rate)).fold(f64::NEG_INFINITY, f64::max);
            manual - (peak + manual).max(0.0)
        } else {
            manual
        };
        let preamp = 10f64.powf(preamp_db / 20.0);
        let neutral = chains.iter().all(|chain| chain.filters.is_empty() && (chain.band_gain * preamp - 1.0).abs() < 1e-6);
        Self { sample_rate, chains, preamp_db, preamp, neutral }
    }

    /// Rien à faire : les échantillons peuvent passer intacts.
    pub fn is_neutral(&self) -> bool {
        self.neutral
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.chains.len()
    }

    /// Préampli appliqué, automatique compris, en dB.
    pub fn preamp_db(&self) -> f64 {
        self.preamp_db
    }

    /// Courbe entendue sur `channel` à `frequency` Hz, préampli compris, en dB (pour tracer
    /// la courbe dans une interface).
    pub fn response_db(&self, frequency: f64, channel: usize) -> f64 {
        let chain = &self.chains[channel.min(self.chains.len() - 1)];
        20.0 * (chain.magnitude(frequency, self.sample_rate) * self.preamp).max(1e-12).log10()
    }

    /// Filtre un canal sur place (flottants normalisés).
    pub fn process(&mut self, channel: usize, samples: &mut [f32]) {
        let Some(chain) = self.chains.get_mut(channel) else { return };
        let gain = chain.band_gain * self.preamp;
        for sample in samples.iter_mut() {
            let mut value = f64::from(*sample) * gain;
            for (filter, state) in chain.filters.iter().zip(chain.states.iter_mut()) {
                value = state.process(filter, value);
            }
            *sample = value as f32;
        }
        for state in &mut chain.states {
            state.flush_denormals();
        }
    }

    /// Filtre les `frames` premières trames de chaque plan.
    pub fn process_planes(&mut self, planes: &mut [Vec<f32>], frames: usize) {
        for (channel, plane) in planes.iter_mut().enumerate() {
            let frames = frames.min(plane.len());
            self.process(channel, &mut plane[..frames]);
        }
    }

    /// Oublie la mémoire des filtres (après un déplacement : le signal n'est plus continu).
    pub fn reset(&mut self) {
        for chain in &mut self.chains {
            chain.states.fill(BiquadState::default());
        }
    }
}

/// Maximum de la courbe d'un canal (dB, préampli exclu).
fn peak_db(chain: &Chain, bands: &[super::EqBand], sample_rate: u32) -> f64 {
    let low = 10.0f64;
    let high = f64::from(sample_rate) * 0.49;
    let response = |frequency: f64| chain.magnitude(frequency, sample_rate);
    const POINTS: usize = 1024;
    let ratio = (high / low).ln() / (POINTS - 1) as f64;
    let mut candidates: Vec<f64> = (0..POINTS).map(|index| low * (ratio * index as f64).exp()).collect();
    // Centres des cloches et plateaux : là où se trouvent les maximums étroits.
    candidates.extend(bands.iter().filter(|band| band.filter.uses_gain() && band.filter != EqFilter::Gain).map(|band| f64::from(band.frequency).clamp(low, high)));
    let (mut best, mut best_value) = (low, 0.0);
    for &frequency in &candidates {
        let value = response(frequency);
        if value > best_value {
            (best, best_value) = (frequency, value);
        }
    }
    // Affinage par section dorée entre les voisins de la grille.
    let step = ratio.exp();
    let (mut a, mut b) = ((best / step).max(low), (best * step).min(high));
    let golden = (5f64.sqrt() - 1.0) / 2.0;
    for _ in 0..40 {
        let (c, d) = (b - golden * (b - a), a + golden * (b - a));
        if response(c) > response(d) {
            b = d;
        } else {
            a = c;
        }
    }
    let refined = response((a + b) / 2.0);
    20.0 * best_value.max(refined).max(1e-12).log10()
}
