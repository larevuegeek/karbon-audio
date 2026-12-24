//! Correspondances de la sortie PulseAudio (formats, positions des canaux) : pures,
//! testées sur tous les systèmes.

use super::audio_output::HardwareSample;
use super::format_candidates::channel_mask;

/// `pa_sample_format_t`.
pub(crate) const FORMAT_S16LE: i32 = 3;
pub(crate) const FORMAT_FLOAT32LE: i32 = 5;
pub(crate) const FORMAT_S32LE: i32 = 7;
pub(crate) const FORMAT_S24LE: i32 = 9;
pub(crate) const FORMAT_S24_32LE: i32 = 11;

pub(crate) fn pulse_format(sample: HardwareSample) -> i32 {
    match sample {
        HardwareSample::S16Le => FORMAT_S16LE,
        HardwareSample::S24Packed => FORMAT_S24LE,
        HardwareSample::S24In32Low => FORMAT_S24_32LE,
        HardwareSample::S32Le => FORMAT_S32LE,
        HardwareSample::F32Le => FORMAT_FLOAT32LE,
    }
}

/// Bits d'un format du mélangeur, `None` pour un format qu'on ne décrit pas (u8, loi A…).
pub(crate) fn pulse_format_bits(format: i32) -> Option<u8> {
    match format {
        3 | 4 => Some(16),
        5 | 6 | 7 | 8 => Some(32),
        9..=12 => Some(24),
        _ => None,
    }
}

/// `pa_channel_position_t` de chaque bit du masque WAVE, dans l'ordre des bits.
const WAVE_POSITIONS: [i32; 18] = [
    1,  // avant gauche
    2,  // avant droit
    3,  // centre
    7,  // LFE
    5,  // arrière gauche
    6,  // arrière droit
    8,  // avant gauche du centre
    9,  // avant droit du centre
    4,  // arrière centre
    10, // côté gauche
    11, // côté droit
    44, // haut centre
    45, // haut avant gauche
    47, // haut avant centre
    46, // haut avant droit
    48, // haut arrière gauche
    50, // haut arrière centre
    49, // haut arrière droit
];
const POSITION_MONO: i32 = 0;
const POSITION_AUX0: i32 = 12;

/// Positions des canaux dans l'ordre où le convertisseur les entrelace (ordre WAVE) ;
/// au-delà des dispositions connues, des canaux auxiliaires.
pub(crate) fn pulse_positions(channels: u16) -> Vec<i32> {
    if channels == 1 {
        return vec![POSITION_MONO];
    }
    let mask = channel_mask(channels);
    if mask == 0 {
        return (0..i32::from(channels)).map(|index| POSITION_AUX0 + index).collect();
    }
    (0..WAVE_POSITIONS.len()).filter(|bit| mask & (1 << bit) != 0).map(|bit| WAVE_POSITIONS[bit]).collect()
}

#[cfg(test)]
#[path = "pulse_plan_tests.rs"]
mod tests;
