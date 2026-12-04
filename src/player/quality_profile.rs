//! Profils de qualité : un compromis entre qualité et robustesse en un seul choix, pour les
//! machines modestes (machine virtuelle, petit serveur ARM, vieux portable).

use super::player_options::PlayerOptions;
use crate::resampler::ResamplerQuality;
use std::io;
use std::str::FromStr;

/// Profil appliqué aux options du lecteur par `PlayerOptions::for_profile`.
///
/// | Profil | Rééchantillonnage | Décodé d'avance | Préchargement | Tampon de la carte |
/// | --- | --- | --- | --- | --- |
/// | `High` | `VeryHigh` (≈ 150 dB) | 10 s | 512 Mio | celui du système |
/// | `Medium` | `High` (≈ 135 dB) | 10 s | 512 Mio | celui du système |
/// | `Low` | `Fast` (≈ 100 dB) | 15 s | 256 Mio | 100 ms |
/// | `Minimal` | `Fast` | 20 s | 256 Mio | 200 ms |
///
/// Le rééchantillonnage ne sert que si la carte refuse la fréquence (ou pour convertir le
/// DSD) : un fichier lu à sa fréquence reste bit-perfect quel que soit le profil. Un
/// tampon de carte plus long résiste mieux aux à-coups, mais retarde d'autant pause et volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "lowercase"))]
pub enum QualityProfile {
    /// Qualité maximale.
    High,
    /// Équilibré : les réglages par défaut du lecteur.
    #[default]
    Medium,
    /// Compatibilité : moins de calcul, plus de marge.
    Low,
    /// Machine très limitée (machine virtuelle sans accélération, vieux processeur).
    Minimal,
}

impl QualityProfile {
    pub const ALL: [Self; 4] = [Self::High, Self::Medium, Self::Low, Self::Minimal];

    /// Identifiant stable (`high`, `medium`, `low`, `minimal`), pour une configuration.
    pub fn name(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Minimal => "minimal",
        }
    }

    /// Profil adapté à la machine : `Minimal` pour une machine virtuelle de moins de
    /// 4 cœurs, `Medium` pour une machine virtuelle ou un processeur de moins de 4 cœurs,
    /// `High` sinon. La virtualisation n'est reconnue que sous Linux.
    pub fn detect() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self::for_host(is_virtualized(), cores)
    }

    pub(super) fn for_host(virtualized: bool, cores: usize) -> Self {
        match (virtualized, cores >= 4) {
            (true, false) => Self::Minimal,
            (true, true) | (false, false) => Self::Medium,
            (false, true) => Self::High,
        }
    }

    /// Applique le profil à `options` ; le reste (sortie, volume, égaliseur…) est gardé.
    pub fn apply(self, options: &mut PlayerOptions) {
        let (quality, buffer_seconds, preload_mib, buffer_ms) = match self {
            Self::High => (ResamplerQuality::VeryHigh, 10.0, 512, 0),
            Self::Medium => (ResamplerQuality::High, 10.0, 512, 0),
            Self::Low => (ResamplerQuality::Fast, 15.0, 256, 100),
            Self::Minimal => (ResamplerQuality::Fast, 20.0, 256, 200),
        };
        options.resampler_quality = quality;
        options.buffer_seconds = buffer_seconds;
        options.preload_bytes = preload_mib << 20;
        options.output.buffer_ms = buffer_ms;
    }
}

impl FromStr for QualityProfile {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Self> {
        let wanted = text.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|profile| profile.name() == wanted)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("Profil inconnu : {text}")))
    }
}

impl PlayerOptions {
    /// Options par défaut réglées pour `profile`.
    pub fn for_profile(profile: QualityProfile) -> Self {
        let mut options = Self::default();
        profile.apply(&mut options);
        options
    }
}

/// Machine virtuelle : drapeau `hypervisor` du processeur (Linux). Ailleurs, l'indice est
/// trompeur (Windows le montre aussi sur une machine réelle quand Hyper-V est actif).
fn is_virtualized() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/cpuinfo").is_ok_and(|text| text.lines().any(|line| line.starts_with("flags") && line.split_whitespace().any(|flag| flag == "hypervisor")))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(test)]
#[path = "quality_profile_tests.rs"]
mod tests;
