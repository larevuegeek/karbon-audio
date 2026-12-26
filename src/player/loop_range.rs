//! Boucle A-B : la partie d'une piste rejouée sans fin (musique de jeu : une intro, puis une
//! partie faite pour tourner).

use crate::decoder::{AudioSpec, SampleFormat};
use std::io;

/// Boucle d'une piste, en secondes depuis son début (celui de la plage pour une piste CUE) :
/// arrivée à `end`, la lecture reprend à `start`. Chaque borne est ramenée à l'échantillon le
/// plus proche : un point compté en échantillons, divisé par la fréquence du fichier, tombe juste.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LoopRange {
    pub start: f64,
    /// `None` : la fin de la piste.
    #[cfg_attr(feature = "serde", serde(default))]
    pub end: Option<f64>,
}

impl LoopRange {
    /// Boucle la plus courte acceptée, en secondes.
    pub const MIN_SECONDS: f64 = 0.1;

    pub fn new(start: f64, end: Option<f64>) -> Self {
        Self { start, end }
    }

    pub(super) fn validate(self) -> io::Result<()> {
        let bounded = self.end.is_none_or(|end| end.is_finite() && end - self.start >= Self::MIN_SECONDS);
        if self.start.is_finite() && self.start >= 0.0 && bounded {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "Boucle invalide : fin avant le début, ou trop courte"))
        }
    }

    /// Bornes en trames du décodeur ; en DSD, sur une trame DoP (16 échantillons).
    pub(super) fn frames(self, spec: AudioSpec) -> (u64, Option<u64>) {
        let at = |seconds: f64| {
            let frame = (seconds * f64::from(spec.sample_rate)).round() as u64;
            if spec.format == SampleFormat::Dsd { frame & !15 } else { frame }
        };
        (at(self.start), self.end.map(at))
    }
}
