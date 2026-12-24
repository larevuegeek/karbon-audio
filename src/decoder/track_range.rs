//! Plage d'une piste dans son fichier (feuille CUE) : début et fin en trames de 1/75 s.

/// Plage d'une piste, en trames CUE de 1/75 s (`INDEX 01 mm:ss:ff`). La fin d'une piste est
/// le début de la suivante : deux pistes voisines se touchent à l'échantillon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackRange {
    pub start: u64,
    /// `None` : jusqu'à la fin du fichier (dernière piste).
    pub end: Option<u64>,
}

impl TrackRange {
    /// Trames CUE par seconde.
    pub const FRAMES_PER_SECOND: u64 = 75;

    pub fn new(start: u64, end: Option<u64>) -> Self {
        Self { start, end }
    }

    /// Début et longueur en échantillons par canal (en bits pour le DSD) à `sample_rate`.
    pub fn samples(self, sample_rate: u32) -> (u64, Option<u64>) {
        let at = |frames: u64| (u128::from(frames) * u128::from(sample_rate) / u128::from(Self::FRAMES_PER_SECOND)) as u64;
        let start = at(self.start);
        (start, self.end.map(|end| at(end).saturating_sub(start)))
    }
}
