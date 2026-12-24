//! Ce qu'un périphérique accepte sans conversion, sondé sans rien jouer : de quoi remplir
//! une page de réglages (fréquences, résolutions, DSD en DoP, format du mixeur).

use super::audio_output::{HardwareSample, dop_pcm_rate};
use super::format_candidates::{SampleCandidate, sample_candidates};
use crate::decoder::{AudioSpec, SampleFormat};

/// Capacités d'une sortie, en stéréo. Les listes sont vides pour une sortie qui ne
/// s'ouvre qu'à travers une couche de conversion (périphérique ALSA autre que `hw:`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DeviceCapabilities {
    /// Fréquences acceptées en exclusif (bit-perfect), croissantes.
    pub exclusive_rates: Vec<u32>,
    /// Résolutions entières acceptées en exclusif, en bits utiles (16, 24, 32).
    pub exclusive_bits: Vec<u8>,
    /// Flottant 32 bits accepté en exclusif.
    pub exclusive_float: bool,
    /// Débits DSD transmissibles en DoP (2 822 400 pour le DSD64…).
    pub dop_rates: Vec<u32>,
    /// Format du mixeur du système (mode partagé), quand le système le donne.
    pub mix_rate: Option<u32>,
    pub mix_bits: Option<u8>,
    pub mix_channels: Option<u16>,
    /// Tampon accepté par le pilote, en trames (plus petit, plus grand) ; macOS seulement.
    pub buffer_frames: Option<(u32, u32)>,
}

/// Fréquences sondées : celles de la musique, pas de la téléphonie.
pub(crate) const PROBE_RATES: [u32; 10] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000];
/// DSD64, DSD128 et DSD256 (porteurs DoP à 176,4, 352,8 et 705,6 kHz).
pub(crate) const DSD_RATES: [u32; 3] = [2_822_400, 5_644_800, 11_289_600];

impl DeviceCapabilities {
    /// Sonde chaque fréquence avec chaque conteneur ; `accepts(rate, candidate)` : la
    /// sortie prend ce format tel quel, en stéréo. `low_aligned_24` : comme pour
    /// `sample_candidates`. Chaque combinaison n'est demandée qu'une fois.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn probe(low_aligned_24: bool, mut accepts: impl FnMut(u32, SampleCandidate) -> bool) -> Self {
        let mut known: Vec<((u32, HardwareSample, u8), bool)> = Vec::new();
        let mut test = |rate: u32, candidate: SampleCandidate| {
            let key = (rate, candidate.sample, candidate.valid_bits);
            if let Some(&(_, answer)) = known.iter().find(|(known, _)| *known == key) {
                return answer;
            }
            let answer = accepts(rate, candidate);
            known.push((key, answer));
            answer
        };
        // Les candidats d'un 16 bits couvrent tous les conteneurs : 16, 24 (deux formes), 32, flottant.
        let containers = sample_candidates(&AudioSpec { sample_rate: 0, channels: 2, format: SampleFormat::Int { bits: 16 } }, low_aligned_24);
        let mut capabilities = Self::default();
        for rate in PROBE_RATES {
            let mut accepted = false;
            for &candidate in &containers {
                if !test(rate, candidate) {
                    continue;
                }
                accepted = true;
                if candidate.sample == HardwareSample::F32Le {
                    capabilities.exclusive_float = true;
                } else if !capabilities.exclusive_bits.contains(&candidate.valid_bits) {
                    capabilities.exclusive_bits.push(candidate.valid_bits);
                }
            }
            if accepted {
                capabilities.exclusive_rates.push(rate);
            }
        }
        capabilities.exclusive_bits.sort_unstable();
        for rate in DSD_RATES {
            let carrier = dop_pcm_rate(rate);
            let spec = AudioSpec { sample_rate: rate, channels: 2, format: SampleFormat::Dsd };
            if capabilities.exclusive_rates.contains(&carrier) && sample_candidates(&spec, low_aligned_24).into_iter().any(|candidate| test(carrier, candidate)) {
                capabilities.dop_rates.push(rate);
            }
        }
        capabilities
    }
}

#[cfg(test)]
#[path = "device_capabilities_tests.rs"]
mod tests;
