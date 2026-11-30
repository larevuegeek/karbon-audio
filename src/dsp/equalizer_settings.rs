//! Réglages de l'égaliseur paramétrique : bandes, préampli, préréglages graphiques.
//! Données simples (sérialisables avec la fonctionnalité `serde`) ; le traitement est fait
//! par [`super::Equalizer`], construit pour une fréquence et un nombre de canaux.

use super::biquad::EqFilter;
use std::io;
use std::str::FromStr;

/// Q d'une bande d'une octave (égaliseur graphique) : √2.
pub const OCTAVE_Q: f32 = std::f32::consts::SQRT_2;

/// Q par défaut : Butterworth pour les passe-bas et passe-haut.
pub const DEFAULT_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Fréquences centrales de l'égaliseur graphique 10 bandes (octaves ISO).
pub const GRAPHIC_FREQUENCIES: [f32; 10] = [31.0, 63.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0];

/// Une bande de l'égaliseur.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(default))]
pub struct EqBand {
    pub filter: EqFilter,
    /// Fréquence en Hz (centre, milieu de pente d'un plateau, coupure d'un passe-bas).
    pub frequency: f32,
    /// Gain en dB (cloche, plateaux, gain plat ; ignoré par les autres filtres).
    pub gain_db: f32,
    pub q: f32,
    /// Canaux visés (0 : gauche, 1 : droite, puis ordre WAVE : centre, LFE, arrière…) ;
    /// vide : tous.
    pub channels: Vec<u8>,
    /// Bande gardée mais sans effet.
    pub enabled: bool,
}

impl Default for EqBand {
    fn default() -> Self {
        Self { filter: EqFilter::Peak, frequency: 1_000.0, gain_db: 0.0, q: DEFAULT_Q, channels: Vec::new(), enabled: true }
    }
}

impl EqBand {
    pub fn new(filter: EqFilter, frequency: f32, gain_db: f32, q: f32) -> Self {
        Self { filter, frequency, gain_db, q, ..Self::default() }
    }

    pub fn peak(frequency: f32, gain_db: f32, q: f32) -> Self {
        Self::new(EqFilter::Peak, frequency, gain_db, q)
    }

    pub fn low_shelf(frequency: f32, gain_db: f32, q: f32) -> Self {
        Self::new(EqFilter::LowShelf, frequency, gain_db, q)
    }

    pub fn high_shelf(frequency: f32, gain_db: f32, q: f32) -> Self {
        Self::new(EqFilter::HighShelf, frequency, gain_db, q)
    }

    pub fn low_pass(frequency: f32, q: f32) -> Self {
        Self::new(EqFilter::LowPass, frequency, 0.0, q)
    }

    pub fn high_pass(frequency: f32, q: f32) -> Self {
        Self::new(EqFilter::HighPass, frequency, 0.0, q)
    }

    pub fn band_pass(frequency: f32, q: f32) -> Self {
        Self::new(EqFilter::BandPass, frequency, 0.0, q)
    }

    pub fn notch(frequency: f32, q: f32) -> Self {
        Self::new(EqFilter::Notch, frequency, 0.0, q)
    }

    pub fn all_pass(frequency: f32, q: f32) -> Self {
        Self::new(EqFilter::AllPass, frequency, 0.0, q)
    }

    /// Gain plat, utile limité à certains canaux (balance, préampli d'un côté).
    pub fn gain(gain_db: f32) -> Self {
        Self::new(EqFilter::Gain, 0.0, gain_db, DEFAULT_Q)
    }

    /// Limite la bande à ces canaux.
    pub fn on_channels(mut self, channels: &[u8]) -> Self {
        self.channels = channels.to_vec();
        self
    }

    /// La bande agit sur le canal `channel`.
    pub fn applies_to(&self, channel: usize) -> bool {
        self.enabled && (self.channels.is_empty() || self.channels.iter().any(|&index| usize::from(index) == channel))
    }

    /// La bande ne change rien au signal.
    pub fn is_neutral(&self) -> bool {
        !self.enabled || (self.filter.uses_gain() && self.gain_db.abs() < 1e-3)
    }
}

/// Réglages complets.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(default))]
pub struct EqualizerSettings {
    /// Préampli manuel en dB, appliqué à tous les canaux.
    pub preamp_db: f32,
    /// Atténuation automatique : ce que les bandes ajoutent au-dessus de 0 dB (préampli
    /// manuel compris) est retiré, pour que l'égaliseur n'écrête jamais.
    pub auto_preamp: bool,
    pub bands: Vec<EqBand>,
}

impl Default for EqualizerSettings {
    fn default() -> Self {
        Self { preamp_db: 0.0, auto_preamp: true, bands: Vec::new() }
    }
}

impl EqualizerSettings {
    pub fn new(bands: Vec<EqBand>) -> Self {
        Self { bands, ..Self::default() }
    }

    /// Égaliseur graphique 10 bandes ([`GRAPHIC_FREQUENCIES`], une octave chacune).
    pub fn graphic(gains_db: [f32; 10]) -> Self {
        Self::new(GRAPHIC_FREQUENCIES.iter().zip(gains_db).map(|(&frequency, gain)| EqBand::peak(frequency, gain, OCTAVE_Q)).collect())
    }

    pub fn preset(preset: EqPreset) -> Self {
        Self::graphic(preset.gains_db())
    }

    /// Les réglages ne changent rien : la lecture reste bit-perfect.
    pub fn is_neutral(&self) -> bool {
        self.preamp_db.abs() < 1e-3 && self.bands.iter().all(EqBand::is_neutral)
    }

    /// Valeurs utilisables (fréquences et Q positifs, nombres finis, gains de ±40 dB au plus).
    pub fn validate(&self) -> io::Result<()> {
        let invalid = |message: String| Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        if !self.preamp_db.is_finite() || self.preamp_db.abs() > 40.0 {
            return invalid(format!("Préampli invalide : {} dB", self.preamp_db));
        }
        for (index, band) in self.bands.iter().enumerate() {
            if band.filter != EqFilter::Gain && !(band.frequency.is_finite() && band.frequency > 0.0) {
                return invalid(format!("Bande {} : fréquence invalide ({} Hz)", index + 1, band.frequency));
            }
            if band.filter != EqFilter::Gain && !(band.q.is_finite() && band.q > 0.0 && band.q <= 100.0) {
                return invalid(format!("Bande {} : Q invalide ({})", index + 1, band.q));
            }
            if !band.gain_db.is_finite() || band.gain_db.abs() > 40.0 {
                return invalid(format!("Bande {} : gain invalide ({} dB)", index + 1, band.gain_db));
            }
        }
        Ok(())
    }

    /// Nombre de canaux que les bandes visent nommément (au moins 1).
    pub fn referenced_channels(&self) -> usize {
        self.bands.iter().flat_map(|band| band.channels.iter()).map(|&index| usize::from(index) + 1).max().unwrap_or(1)
    }
}

/// Préréglages de l'égaliseur graphique.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EqPreset {
    Flat,
    BassBoost,
    BassCut,
    TrebleBoost,
    TrebleCut,
    Vocal,
    Loudness,
    Rock,
    Pop,
    Jazz,
    Classical,
    Electronic,
    Acoustic,
}

impl EqPreset {
    pub const ALL: [Self; 13] = [
        Self::Flat,
        Self::BassBoost,
        Self::BassCut,
        Self::TrebleBoost,
        Self::TrebleCut,
        Self::Vocal,
        Self::Loudness,
        Self::Rock,
        Self::Pop,
        Self::Jazz,
        Self::Classical,
        Self::Electronic,
        Self::Acoustic,
    ];

    /// Identifiant stable (`bass_boost`…), pour une configuration ou une URL.
    pub fn name(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::BassBoost => "bass_boost",
            Self::BassCut => "bass_cut",
            Self::TrebleBoost => "treble_boost",
            Self::TrebleCut => "treble_cut",
            Self::Vocal => "vocal",
            Self::Loudness => "loudness",
            Self::Rock => "rock",
            Self::Pop => "pop",
            Self::Jazz => "jazz",
            Self::Classical => "classical",
            Self::Electronic => "electronic",
            Self::Acoustic => "acoustic",
        }
    }

    /// Gains des 10 bandes, de 31 Hz à 16 kHz.
    pub fn gains_db(self) -> [f32; 10] {
        match self {
            Self::Flat => [0.0; 10],
            Self::BassBoost => [6.0, 5.0, 4.0, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
            Self::BassCut => [-6.0, -5.0, -4.0, -2.0, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
            Self::TrebleBoost => [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 2.0, 4.0, 5.0, 6.0],
            Self::TrebleCut => [0.0, 0.0, 0.0, 0.0, 0.0, -0.5, -2.0, -4.0, -5.0, -6.0],
            Self::Vocal => [-2.0, -2.0, -1.0, 0.0, 2.0, 3.0, 3.0, 2.0, 0.0, -1.0],
            Self::Loudness => [5.0, 4.0, 2.0, 0.0, -1.0, 0.0, 0.0, 1.0, 3.0, 4.0],
            Self::Rock => [5.0, 4.0, 3.0, 1.0, -1.0, -1.0, 1.0, 3.0, 4.0, 5.0],
            Self::Pop => [-1.0, 1.0, 3.0, 4.0, 3.0, 0.0, -1.0, -1.0, 1.0, 2.0],
            Self::Jazz => [3.0, 2.0, 1.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0],
            Self::Classical => [4.0, 3.0, 2.0, 1.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0],
            Self::Electronic => [5.0, 4.0, 1.0, 0.0, -2.0, 2.0, 1.0, 1.0, 4.0, 5.0],
            Self::Acoustic => [4.0, 3.0, 2.0, 1.0, 1.0, 1.0, 2.0, 2.0, 3.0, 2.0],
        }
    }
}

impl FromStr for EqPreset {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Self> {
        let wanted = text.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        Self::ALL
            .into_iter()
            .find(|preset| preset.name() == wanted)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("Préréglage inconnu : {text}")))
    }
}
