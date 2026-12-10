//! Réglages du lecteur : tampon, préchargement, rééchantillonnage, ReplayGain, volume,
//! égaliseur.
//! Par défaut, la chaîne est neutre : les échantillons arrivent intacts à la sortie.

use crate::dsp::EqualizerSettings;
use crate::output::OutputOptions;
use crate::resampler::ResamplerQuality;
use std::time::Duration;

/// Application du ReplayGain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ReplayGainMode {
    #[default]
    Off,
    /// Gain de la piste.
    Track,
    /// Gain de l'album (piste à défaut).
    Album,
    /// Gain de l'album si la piste précédente vient du même album (écoute d'un album en
    /// entier), sinon celui de la piste.
    Smart,
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReplayGainSettings {
    pub mode: ReplayGainMode,
    /// Ajouté au gain lu, en dB.
    pub preamp_db: f32,
    /// Gain appliqué aux fichiers sans ReplayGain, en dB (mode actif seulement, sans
    /// préampli). Tout gain est borné entre −40 et +12 dB.
    pub fallback_db: f32,
    /// Limite le gain pour que la crête annoncée ne dépasse pas la pleine échelle.
    pub prevent_clipping: bool,
}

impl Default for ReplayGainSettings {
    fn default() -> Self {
        Self { mode: ReplayGainMode::Off, preamp_db: 0.0, fallback_db: 0.0, prevent_clipping: true }
    }
}

/// Fondu enchaîné entre deux pistes (PCM seulement ; le DSD reste enchaîné sans blanc).
/// Actif, il fait passer le flux en flottant à une fréquence commune : ce n'est plus
/// bit-perfect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CrossfadeSettings {
    /// Durée du fondu.
    pub duration_ms: u32,
    /// Pas de fondu entre deux pistes d'un même album (enchaînement sans blanc gardé).
    pub skip_same_album: bool,
}

impl Default for CrossfadeSettings {
    fn default() -> Self {
        Self { duration_ms: 5_000, skip_same_album: true }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerOptions {
    pub output: OutputOptions,
    /// Audio décodé d'avance, en secondes : absorbe une lecture lente (partage réseau,
    /// disque en veille, bloc lourd à décoder).
    pub buffer_seconds: f32,
    /// Fichiers suivants de la file lus entièrement en mémoire avant leur tour, dans ce
    /// budget (octets ; 0 : jamais). Un fichier plus grand est lu normalement.
    pub preload_bytes: u64,
    /// Qualité du rééchantillonnage, quand il a lieu.
    pub resampler_quality: ResamplerQuality,
    /// Fréquence de sortie imposée (toutes les pistes PCM rééchantillonnées vers elle).
    pub output_rate: Option<u32>,
    pub replay_gain: ReplayGainSettings,
    /// Volume logiciel initial, de 0 à 1 (1 : intact).
    pub volume: f32,
    /// Fondu enchaîné (`None` : enchaînement sans blanc).
    pub crossfade: Option<CrossfadeSettings>,
    /// Anti-pop : micro-fondus PCM de 5 ms à la pause, au déplacement et à l'arrêt ; en DoP,
    /// silence d'amorce au démarrage du flux et pause en silence DoP (le DAC garde le DSD).
    pub anti_pop: bool,
    /// Silence DoP d'amorce, le temps que le DAC reconnaisse le DSD.
    pub dop_preroll_ms: u32,
    /// Égaliseur paramétrique (`None` : désactivé). Appliqué en sortie, entendu aussitôt ;
    /// jamais sur le DSD (bit-perfect gardé) ; neutre, il laisse les échantillons intacts.
    pub equalizer: Option<EqualizerSettings>,
    /// Vitesse de lecture initiale, de 0,5 à 3 (1 : normale), sans changer la hauteur.
    pub speed: f32,
    /// Pause prolongée : au-delà de ce délai, la sortie est rendue au système (les autres
    /// applications retrouvent la carte, le DAC peut se mettre en veille). La position est
    /// gardée ; la reprise rouvre la sortie et repart de là. `None` : sortie gardée ouverte
    /// pendant toute la pause, reprise instantanée.
    pub release_after_pause: Option<Duration>,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            output: OutputOptions::default(),
            buffer_seconds: 10.0,
            preload_bytes: 512 << 20,
            resampler_quality: ResamplerQuality::High,
            output_rate: None,
            replay_gain: ReplayGainSettings::default(),
            volume: 1.0,
            crossfade: None,
            anti_pop: true,
            dop_preroll_ms: 100,
            equalizer: None,
            speed: 1.0,
            release_after_pause: None,
        }
    }
}
