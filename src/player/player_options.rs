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

/// Sortie gardée ouverte après un arrêt ou la fin de la file : une lecture relancée dans
/// ce délai repart aussitôt (rouvrir un DAC USB prend 1,5 à 2,5 s). `Duration::ZERO` : fermée
/// tout de suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct KeepOutput {
    /// Exclusif, DoP et DSD natif ; en DoP, la carte reçoit du silence DSD (le DAC le garde).
    pub exclusive: Duration,
    /// Partagé (mélangeur du système).
    pub shared: Duration,
}

impl KeepOutput {
    /// Fermée dès l'arrêt.
    pub const NEVER: Self = Self { exclusive: Duration::ZERO, shared: Duration::ZERO };
}

impl Default for KeepOutput {
    fn default() -> Self {
        Self { exclusive: Duration::from_secs(5), shared: Duration::from_secs(30) }
    }
}

/// DSD multicanal (zone multicanal d'un SACD) sur une sortie qui n'en prend que deux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MultichannelDsd {
    /// Converti en PCM, puis réduit en stéréo (ITU-R BS.775).
    #[default]
    Pcm,
    /// Réduit en stéréo puis recodé en DSD au même débit (sigma-delta d'ordre 5) : le DAC
    /// reste en DSD, mais ce n'est plus le flux d'origine. PCM si la sortie refuse le DSD.
    StereoDsd,
}

/// Envoi du DSD à la sortie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DsdOutput {
    /// Natif ou DoP, en exclusif quel que soit `OutputOptions::exclusive` ; PCM si refusé.
    #[default]
    Native,
    /// Toujours converti en PCM (176,4 ou 192 kHz), sans essayer le DoP : pour un DAC qui
    /// ne le décode pas et jouerait un souffle. La sortie suit `exclusive`.
    Pcm,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerOptions {
    pub output: OutputOptions,
    /// Audio décodé d'avance, en secondes : absorbe une lecture lente (partage réseau,
    /// disque en veille, bloc lourd à décoder).
    pub buffer_seconds: f32,
    /// Réserve pendant une piste DSD jouée en DSD (natif ou DoP), si elle dépasse
    /// `buffer_seconds` : un disque ou un iCloud lent ne fait pas décrocher le DAC. Le DSD
    /// garde ses octets bruts : 20 s font 14 Mo en DSD64, 113 Mo en DSD512.
    pub dsd_buffer_seconds: f32,
    /// Fichiers suivants de la file lus entièrement en mémoire avant leur tour, dans ce
    /// budget (octets ; 0 : jamais). Un fichier plus grand est lu normalement.
    pub preload_bytes: u64,
    /// Fichier d'un partage réseau lu en mémoire pendant qu'il joue (jusqu'à `preload_bytes`),
    /// puis lâché : ses tags peuvent être réécrits, le partage peut tomber. Faux par défaut.
    pub load_network_files: bool,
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
    /// Sortie gardée après un arrêt ou la fin de la file (5 s en exclusif, 30 s en partagé).
    pub keep_output_after_stop: KeepOutput,
    /// DSD multicanal sur une sortie stéréo : PCM (par défaut) ou DSD stéréo recodé.
    pub multichannel_dsd: MultichannelDsd,
    /// DSD natif (par défaut) ou toujours converti en PCM.
    pub dsd_output: DsdOutput,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            output: OutputOptions::default(),
            buffer_seconds: 10.0,
            dsd_buffer_seconds: 20.0,
            preload_bytes: 512 << 20,
            load_network_files: false,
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
            keep_output_after_stop: KeepOutput::default(),
            multichannel_dsd: MultichannelDsd::default(),
            dsd_output: DsdOutput::default(),
        }
    }
}
