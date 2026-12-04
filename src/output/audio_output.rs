//! Contrat commun des sorties carte son : le lecteur pousse des blocs décodés, la sortie
//! les convertit au format matériel retenu et bloque au rythme du périphérique.

use crate::decoder::AudioBlock;
use std::fmt;
use std::io;

/// Codage d'un échantillon tel que le périphérique le reçoit (toujours petit-boutiste).
#[cfg_attr(target_os = "macos", allow(dead_code))] // CoreAudio reçoit toujours du Float32
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum HardwareSample {
    /// Entier 16 bits.
    S16Le,
    /// Entier 24 bits tassé sur 3 octets (ALSA `S24_3LE`).
    S24Packed,
    /// Entier 24 bits aligné à droite dans un mot de 32 bits (ALSA `S24_LE`).
    S24In32Low,
    /// Entier 32 bits. Avec `valid_bits = 24`, c'est le « 24 dans 32 » de WASAPI :
    /// les 24 bits utiles occupent le haut du mot, l'octet de poids faible vaut 0.
    S32Le,
    /// Flottant 32 bits normalisé dans [-1, 1].
    F32Le,
}

impl HardwareSample {
    /// Taille d'un échantillon dans le flux, en octets.
    pub fn bytes(self) -> usize {
        match self {
            Self::S16Le => 2,
            Self::S24Packed => 3,
            Self::S24In32Low | Self::S32Le | Self::F32Le => 4,
        }
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))] // utilisé par WASAPI seulement
    pub fn is_float(self) -> bool {
        self == Self::F32Le
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::S16Le => "S16LE",
            Self::S24Packed => "S24_3LE",
            Self::S24In32Low => "S24LE (24 dans 32, aligné bas)",
            Self::S32Le => "S32LE",
            Self::F32Le => "F32LE",
        }
    }
}

/// Format réellement négocié avec le périphérique.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HardwareFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample: HardwareSample,
    /// Bits utiles dans le conteneur : 24 pour du 24 bits transporté dans 32 bits.
    pub valid_bits: u8,
    /// Accès exclusif au périphérique (WASAPI exclusif, `hw:` ALSA) : aucun mixeur système.
    pub exclusive: bool,
    /// Les échantillons du fichier arrivent intacts au convertisseur (pas de rééchantillonnage,
    /// pas de mixage, pas de réduction de résolution).
    pub bit_perfect: bool,
    /// Flux DSD encapsulé en DoP : 2 octets DSD par canal dans chaque mot de 24 bits.
    pub dop: bool,
    /// Taille d'une écriture vers le matériel, en trames.
    pub period_frames: u32,
    /// Capacité totale du tampon matériel, en trames.
    pub buffer_frames: u32,
    /// Ce que le système fait derrière nous, ou pourquoi on s'est replié.
    pub note: Option<String>,
}

impl HardwareFormat {
    /// Nombre de trames source représentées par une trame matérielle (16 bits DSD par trame DoP).
    pub fn source_frames_per_hardware_frame(&self) -> u64 {
        if self.dop { 16 } else { 1 }
    }

}

impl fmt::Display for HardwareFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} Hz, {} canaux, {} ({} bits utiles), {}{}, période {} / tampon {} trames — {}",
            self.sample_rate,
            self.channels,
            self.sample.name(),
            self.valid_bits,
            if self.exclusive { "exclusif" } else { "partagé" },
            if self.dop { ", DoP" } else { "" },
            self.period_frames,
            self.buffer_frames,
            if self.bit_perfect { "bit-perfect" } else { "converti" },
        )?;
        if let Some(note) = &self.note {
            write!(f, " ({note})")?;
        }
        Ok(())
    }
}

/// Périphérique de sortie annoncé par le système.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OutputDevice {
    /// Identifiant stable à repasser dans `OutputOptions::device_id`.
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Préférences d'ouverture d'un flux.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OutputOptions {
    /// Identifiant, numéro dans la liste ou morceau du nom ; `None` = périphérique par défaut.
    pub device_id: Option<String>,
    /// Demander l'accès exclusif (bit-perfect) ; repli partagé si le périphérique refuse.
    pub exclusive: bool,
    /// Taille du tampon matériel souhaitée en millisecondes (0 = valeur du backend).
    pub buffer_ms: u32,
    /// En exclusif, un format refusé (fréquence, profondeur) renvoie une erreur
    /// `Unsupported` au lieu de basculer en partagé : l'appelant rééchantillonne lui-même.
    /// Un périphérique occupé ou absent bascule toujours en partagé.
    pub strict_exclusive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputState {
    /// Ouvert, rien n'est en cours de restitution (avant le premier tampon ou après flush/drain).
    Stopped,
    Playing,
    Paused,
    Closed,
}

/// Flux ouvert vers un périphérique.
///
/// Les positions sont comptées en trames matérielles depuis l'ouverture ou le dernier `flush`.
pub trait AudioOutput: Send {
    fn format(&self) -> &HardwareFormat;

    fn state(&self) -> OutputState;

    /// Dither TPDF (±1 LSB) quand des flottants sont ramenés à des entiers de 24 bits ou
    /// moins : l'erreur d'arrondi devient un bruit blanc au lieu d'une distorsion. Sans effet
    /// sur les entiers transmis tels quels (bit-perfect) ni vers une sortie flottante.
    fn set_dither(&mut self, enabled: bool);

    /// Convertit et pousse des trames du bloc à partir de `offset` (en trames source).
    /// Bloque au plus le temps d'une période matérielle quand le tampon est plein.
    /// Renvoie le nombre de trames source consommées (au moins une si `offset < frames`).
    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize>;

    /// Joue tout ce qui a été écrit puis s'arrête (fin de piste).
    fn drain(&mut self) -> io::Result<()>;

    fn pause(&mut self) -> io::Result<()>;

    fn resume(&mut self) -> io::Result<()>;

    /// Abandonne immédiatement les trames en attente (déplacement, arrêt) ; les compteurs repartent de 0.
    fn flush(&mut self) -> io::Result<()>;

    /// Trames réellement restituées, d'après l'horloge du périphérique.
    fn played_frames(&self) -> io::Result<u64>;

    /// Trames écrites mais pas encore entendues (tampon logiciel + matériel).
    fn latency_frames(&self) -> io::Result<u64>;

    /// Libère le périphérique ; l'objet devient inutilisable (`Drop` le fait aussi).
    fn close(&mut self) -> io::Result<()>;

    /// Tampon de plusieurs secondes (appareil réseau) : pause, déplacement et arrêt le
    /// vident aussitôt au lieu d'attendre qu'il soit joué, et la reprise repart de la
    /// position entendue.
    fn deep_buffer(&self) -> bool {
        false
    }
}

/// Erreur « la sortie ne sait pas lire ce flux » : l'appelant choisit un autre chemin.
pub(crate) fn output_unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}

/// Fréquence PCM qui porte un flux DSD en DoP : 16 bits DSD par trame PCM.
pub fn dop_pcm_rate(dsd_bit_rate: u32) -> u32 {
    dsd_bit_rate / 16
}

