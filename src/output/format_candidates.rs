//! Ordre d'essai des formats matériels en accès exclusif : d'abord ceux qui transportent les
//! échantillons sans les toucher (bit-perfect), puis les replis avec conversion.

use super::audio_output::{HardwareSample, dop_pcm_rate};
use crate::decoder::{AudioSpec, SampleFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleCandidate {
    pub sample: HardwareSample,
    pub valid_bits: u8,
    /// Les échantillons source passent sans modification de valeur.
    pub lossless: bool,
}

/// Fréquence matérielle nécessaire pour ce flux (DSD : fréquence porteuse DoP).
pub fn hardware_rate(spec: &AudioSpec) -> u32 {
    match spec.format {
        SampleFormat::Dsd => dop_pcm_rate(spec.sample_rate),
        _ => spec.sample_rate,
    }
}

/// Candidats pour un flux, du plus fidèle au moins fidèle.
/// `low_aligned_24` : le backend connaît le 24 dans 32 aligné bas (ALSA `S24_LE`) ;
/// sinon le 24 dans 32 est le `S32LE` à 24 bits utiles (WASAPI, CoreAudio).
pub fn sample_candidates(spec: &AudioSpec, low_aligned_24: bool) -> Vec<SampleCandidate> {
    let candidate = |sample, valid_bits, lossless| SampleCandidate { sample, valid_bits, lossless };
    let in32 = if low_aligned_24 {
        candidate(HardwareSample::S24In32Low, 24, true)
    } else {
        candidate(HardwareSample::S32Le, 24, true)
    };
    match spec.format {
        // DoP : un mot de 24 bits par canal, rien d'autre ne transporte les marqueurs.
        SampleFormat::Dsd => {
            let mut list = vec![candidate(HardwareSample::S24Packed, 24, true), in32];
            if low_aligned_24 {
                list.push(candidate(HardwareSample::S32Le, 24, true));
            }
            list
        }
        SampleFormat::Int { bits } if bits <= 16 => vec![
            candidate(HardwareSample::S16Le, 16, true),
            in32,
            candidate(HardwareSample::S24Packed, 24, true),
            candidate(HardwareSample::S32Le, 32, true),
            candidate(HardwareSample::F32Le, 32, false),
        ],
        SampleFormat::Int { bits } if bits <= 24 => vec![
            candidate(HardwareSample::S24Packed, 24, true),
            in32,
            candidate(HardwareSample::S32Le, 32, true),
            candidate(HardwareSample::F32Le, 32, false),
            candidate(HardwareSample::S16Le, 16, false),
        ],
        SampleFormat::Int { .. } => vec![
            candidate(HardwareSample::S32Le, 32, true),
            candidate(HardwareSample::F32Le, 32, false),
            in32.lossy(),
            candidate(HardwareSample::S24Packed, 24, false),
            candidate(HardwareSample::S16Le, 16, false),
        ],
        SampleFormat::Float => vec![
            candidate(HardwareSample::F32Le, 32, true),
            candidate(HardwareSample::S32Le, 32, false),
            in32.lossy(),
            candidate(HardwareSample::S24Packed, 24, false),
            candidate(HardwareSample::S16Le, 16, false),
        ],
    }
}

impl SampleCandidate {
    fn lossy(self) -> Self {
        Self { lossless: false, ..self }
    }
}

/// Masque de position des haut-parleurs (WAVEFORMATEXTENSIBLE / ordre FLAC et WAV).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // utilisé par WASAPI seulement
pub fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,   // centre
        2 => 0x3,   // avant gauche/droite
        3 => 0x7,   // + centre
        4 => 0x33,  // quadriphonie : avant + arrière
        5 => 0x37,  // 5.0 arrière
        6 => 0x3F,  // 5.1 : AvG AvD C LFE ArG ArD
        7 => 0x70F, // 6.1 : AvG AvD C LFE ArC LatG LatD
        8 => 0x63F, // 7.1 : AvG AvD C LFE ArG ArD LatG LatD
        _ => 0,
    }
}

/// Autres masques que certains pilotes attendent pour le même nombre de canaux :
/// 5.1 « côtés » au lieu de « arrière », 7.1 « large » (ancienne disposition de Windows).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // utilisé par WASAPI seulement
pub fn alternate_channel_masks(channels: u16) -> &'static [u32] {
    match channels {
        6 => &[0x60F], // 5.1 : AvG AvD C LFE LatG LatD
        8 => &[0xFF],  // 7.1 large : AvG AvD C LFE ArG ArD AvCG AvCD
        _ => &[],
    }
}

#[cfg(test)]
#[path = "format_candidates_tests.rs"]
mod tests;
