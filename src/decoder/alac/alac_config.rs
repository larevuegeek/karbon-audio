//! Configuration ALAC (« magic cookie », ALACSpecificConfig d'Apple) et ordre des canaux.

use crate::decoder::{invalid_data, unsupported};
use std::io;

/// Taille de la partie obligatoire du cookie.
const COOKIE_LEN: usize = 24;
/// Longueur de trame maximale acceptée : 16 fois la valeur standard (4096).
const MAX_FRAME_LENGTH: u32 = 4096 * 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AlacConfig {
    /// Échantillons par canal d'une trame complète.
    pub frame_length: u32,
    pub bit_depth: u8,
    /// Paramètres du codage de Rice adaptatif.
    pub pb: u8,
    pub mb: u8,
    pub kb: u8,
    pub channels: u8,
    pub max_run: u16,
    pub max_frame_bytes: u32,
    pub average_bit_rate: u32,
    pub sample_rate: u32,
}

impl AlacConfig {
    /// Lit le cookie, éventuellement précédé des en-têtes `frma` et `alac` (forme QuickTime).
    pub(crate) fn parse(mut cookie: &[u8]) -> io::Result<Self> {
        for kind in [b"frma", b"alac"] {
            if cookie.len() >= 12 && &cookie[4..8] == kind {
                cookie = &cookie[12..];
            }
        }
        let Some(fields) = cookie.get(..COOKIE_LEN) else {
            return Err(invalid_data("Cookie ALAC trop court"));
        };
        let u32_at = |at: usize| u32::from_be_bytes(fields[at..at + 4].try_into().unwrap());
        let config = Self {
            frame_length: u32_at(0),
            bit_depth: fields[5],
            pb: fields[6],
            mb: fields[7],
            kb: fields[8],
            channels: fields[9],
            max_run: u16::from_be_bytes([fields[10], fields[11]]),
            max_frame_bytes: u32_at(12),
            average_bit_rate: u32_at(16),
            sample_rate: u32_at(20),
        };
        if fields[4] != 0 {
            return Err(unsupported("Version ALAC non prise en charge"));
        }
        if !(1..=32).contains(&config.bit_depth) {
            return Err(invalid_data("Profondeur ALAC invalide"));
        }
        if !(1..=8).contains(&config.channels) {
            return Err(unsupported("Nombre de canaux ALAC non pris en charge"));
        }
        if config.frame_length == 0 || config.frame_length > MAX_FRAME_LENGTH {
            return Err(unsupported("Longueur de trame ALAC non prise en charge"));
        }
        if config.sample_rate == 0 {
            return Err(invalid_data("Fréquence ALAC nulle"));
        }
        Ok(config)
    }
}

/// Plan de sortie de chaque canal ALAC, par nombre de canaux. ALAC range le centre en tête
/// (C L R …) ; la sortie suit l'ordre WAVE (L R C LFE …), comme FLAC et Symphonia.
pub(crate) fn channel_map(channels: u8) -> &'static [usize] {
    const MAPS: [&[usize]; 8] = [
        &[0],
        &[0, 1],
        &[2, 0, 1],                // C L R
        &[2, 0, 1, 3],             // C L R Cs
        &[2, 0, 1, 3, 4],          // C L R Ls Rs
        &[2, 0, 1, 4, 5, 3],       // C L R Ls Rs LFE
        &[2, 0, 1, 5, 6, 4, 3],    // C L R Ls Rs Cs LFE
        &[2, 4, 5, 0, 1, 6, 7, 3], // C Lc Rc L R Ls Rs LFE
    ];
    MAPS[usize::from(channels.clamp(1, 8)) - 1]
}
