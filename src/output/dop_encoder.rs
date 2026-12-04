//! DoP (DSD over PCM, v1.1) : le flux DSD voyage dans des mots PCM de 24 bits.
//! Chaque mot porte un marqueur dans l'octet de poids fort (0x05 puis 0xFA, en alternance
//! d'une trame à l'autre) et 16 bits DSD du canal dessous : le premier octet dans le temps
//! occupe les bits 15..8. La fréquence PCM vaut donc le débit DSD / 16 (DSD64 → 176 400 Hz).
//! Le convertisseur du DAC reconnaît les marqueurs et restitue le DSD natif ; tout traitement
//! (volume, rééchantillonnage, mixage) détruirait les marqueurs : DoP exige un chemin bit-perfect.
//!
//! En `F32Le` (IOProc CoreAudio), le mot signé de 24 bits `w` devient `w / 2^23` : valeur
//! exacte (la mantisse d'un f32 fait 24 bits), bornée à ±0,05 par les marqueurs, et que le HAL
//! reconvertit à l'identique vers l'entier du DAC (multiplication par une puissance de deux).
//! Aucun volume ni gain n'est appliqué sur ce chemin.

use super::audio_output::{HardwareSample, output_unsupported};
use crate::decoder::AudioBlock;
use std::io;

pub const DOP_MARKER_FIRST: u8 = 0x05;
pub const DOP_MARKER_SECOND: u8 = 0xFA;
/// Motif DSD de silence (densité de 1 égale à 50 %).
pub const DSD_SILENCE: u8 = 0x69;

pub struct DopEncoder {
    channels: usize,
    target: HardwareSample,
    /// Marqueur de la prochaine trame : `true` = 0x05.
    next_first: bool,
    /// Octet DSD laissé seul en fin de bloc, par canal, en attente de son partenaire.
    pending: Vec<u8>,
    has_pending: bool,
}

impl DopEncoder {
    pub fn new(channels: usize, target: HardwareSample) -> io::Result<Self> {
        match target {
            HardwareSample::S24Packed | HardwareSample::S24In32Low | HardwareSample::S32Le | HardwareSample::F32Le => Ok(Self {
                channels,
                target,
                next_first: true,
                pending: vec![0; channels],
                has_pending: false,
            }),
            _ => Err(output_unsupported(
                "DoP exige un conteneur d'au moins 24 bits (S24_3LE, S24LE, S32LE ou F32LE exact)",
            )),
        }
    }

    pub fn reset(&mut self) {
        self.has_pending = false;
        self.next_first = true;
    }

    /// Encode les bits DSD du bloc à partir de `offset` (multiple de 8). Renvoie
    /// `(bits DSD consommés par canal, trames PCM écrites)`.
    pub fn encode(&mut self, block: &AudioBlock<'_>, offset: usize, out: &mut [u8]) -> io::Result<(usize, usize)> {
        if !offset.is_multiple_of(8) {
            return Err(output_unsupported("Position DSD non alignée sur un octet"));
        }
        let frame_bytes = self.target.bytes() * self.channels;
        let capacity = out.len() / frame_bytes;
        let start = offset / 8;
        let total = block.frames.div_ceil(8);
        let remaining = total.saturating_sub(start);
        let mut planes_ok = true;
        for channel in 0..self.channels {
            planes_ok &= block.dsd_plane(channel).is_some_and(|plane| plane.len() >= total);
        }
        if !planes_ok {
            return Err(output_unsupported("Bloc DSD incomplet : canal ou octets manquants"));
        }
        let plane = |channel: usize| block.dsd_plane(channel).unwrap_or_default();

        let mut written = 0;
        let mut used = 0;
        // 1. Compléter l'octet laissé en attente par le bloc précédent.
        if self.has_pending && remaining >= 1 && capacity >= 1 {
            let marker = self.take_marker();
            for channel in 0..self.channels {
                let at = channel * self.target.bytes();
                self.put(&mut out[at..], marker, self.pending[channel], plane(channel)[start]);
            }
            self.has_pending = false;
            written = 1;
            used = 1;
        }
        // 2. Paires d'octets complètes.
        let pairs = if self.has_pending { 0 } else { ((remaining - used) / 2).min(capacity - written) };
        for pair in 0..pairs {
            let marker = self.take_marker();
            let frame_at = (written + pair) * frame_bytes;
            let byte_at = start + used + pair * 2;
            for channel in 0..self.channels {
                let p = plane(channel);
                let at = frame_at + channel * self.target.bytes();
                self.put(&mut out[at..], marker, p[byte_at], p[byte_at + 1]);
            }
        }
        written += pairs;
        used += pairs * 2;
        // 3. Un octet orphelin en fin de bloc : il attend le bloc suivant.
        if !self.has_pending && remaining - used == 1 && written < capacity {
            for channel in 0..self.channels {
                self.pending[channel] = plane(channel)[start + used];
            }
            self.has_pending = true;
            used += 1;
        }
        let consumed = (used * 8).min(block.frames - offset);
        Ok((consumed, written))
    }

    /// Trames de silence DoP (marqueurs valides, motif 0x69) : le DAC reste en mode DSD.
    pub fn silence(&mut self, out: &mut [u8]) {
        let frame_bytes = self.target.bytes() * self.channels;
        let frames = out.len() / frame_bytes;
        for frame in 0..frames {
            let marker = self.take_marker();
            for channel in 0..self.channels {
                let at = frame * frame_bytes + channel * self.target.bytes();
                self.put(&mut out[at..], marker, DSD_SILENCE, DSD_SILENCE);
            }
        }
    }

    fn take_marker(&mut self) -> u8 {
        let marker = dop_marker(self.next_first);
        self.next_first = !self.next_first;
        marker
    }

    /// Écrit le mot de 24 bits `marker | first | second` dans le conteneur choisi.
    fn put(&self, out: &mut [u8], marker: u8, first: u8, second: u8) {
        match self.target {
            HardwareSample::S24Packed => out[..3].copy_from_slice(&[second, first, marker]),
            HardwareSample::S24In32Low => out[..4].copy_from_slice(&[second, first, marker, 0]),
            HardwareSample::F32Le => out[..4].copy_from_slice(&dop_word_f32(marker, first, second).to_le_bytes()),
            // 24 utiles dans le haut du mot de 32 bits (format WASAPI).
            _ => out[..4].copy_from_slice(&[0, second, first, marker]),
        }
    }
}

/// Pleine échelle d'un mot de 24 bits signé.
const WORD_SCALE: f32 = 8_388_608.0;

/// Mot DoP `marker | first | second` (24 bits signés) en flottant exact : `w / 2^23`.
pub fn dop_word_f32(marker: u8, first: u8, second: u8) -> f32 {
    let word = i32::from_be_bytes([marker, first, second, 0]) >> 8;
    word as f32 / WORD_SCALE
}

/// Remplace le marqueur d'un mot DoP flottant, sans toucher aux 16 bits DSD.
pub fn restamp_dop_f32(sample: f32, marker: u8) -> f32 {
    let [_, _, first, second] = ((sample * WORD_SCALE) as i32).to_be_bytes();
    dop_word_f32(marker, first, second)
}

/// Marqueur de la trame suivante : `true` = 0x05.
pub fn dop_marker(first: bool) -> u8 {
    if first { DOP_MARKER_FIRST } else { DOP_MARKER_SECOND }
}

#[cfg(test)]
#[path = "dop_encoder_tests.rs"]
mod tests;
