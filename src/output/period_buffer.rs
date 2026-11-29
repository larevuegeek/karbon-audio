//! Tampon d'une période matérielle, partagé par tous les backends : les blocs du décodeur
//! (taille libre) y sont convertis jusqu'à former une période complète, que le backend
//! remet d'un coup au périphérique. Alloué une fois à l'ouverture.

use super::audio_output::HardwareFormat;
use super::sample_converter::SampleConverter;
use crate::decoder::{AudioBlock, AudioSpec};
use std::io;

pub struct PeriodBuffer {
    converter: SampleConverter,
    bytes: Vec<u8>,
    frame_bytes: usize,
    capacity_frames: usize,
    filled_frames: usize,
}

impl PeriodBuffer {
    pub fn new(source: AudioSpec, format: &HardwareFormat, period_frames: usize) -> io::Result<Self> {
        let converter = SampleConverter::new(source, format)?;
        let frame_bytes = converter.frame_bytes();
        let capacity_frames = period_frames.max(1);
        Ok(Self {
            converter,
            bytes: vec![0; capacity_frames * frame_bytes],
            frame_bytes,
            capacity_frames,
            filled_frames: 0,
        })
    }

    pub fn set_dither(&mut self, enabled: bool) {
        self.converter.set_dither(enabled);
    }

    /// Convertit ce qui tient encore dans la période. Renvoie les trames source consommées.
    pub fn fill(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        let start = self.filled_frames * self.frame_bytes;
        let (consumed, written) = self.converter.convert(block, offset, &mut self.bytes[start..])?;
        self.filled_frames += written;
        Ok(consumed)
    }

    /// Complète la période avec du silence ; renvoie le nombre de trames ajoutées.
    pub fn pad_with_silence(&mut self) -> usize {
        let added = self.capacity_frames - self.filled_frames;
        let start = self.filled_frames * self.frame_bytes;
        self.converter.silence(&mut self.bytes[start..]);
        self.filled_frames = self.capacity_frames;
        added
    }

    /// Une période entière de silence (vidage du tampon exclusif en fin de piste).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))] // utilisé par WASAPI seulement
    pub fn fill_silence(&mut self) {
        self.filled_frames = 0;
        self.pad_with_silence();
    }

    pub fn is_full(&self) -> bool {
        self.filled_frames == self.capacity_frames
    }

    pub fn is_empty(&self) -> bool {
        self.filled_frames == 0
    }

    pub fn frames(&self) -> usize {
        self.filled_frames
    }

    /// Octets prêts à partir vers le matériel.
    pub fn filled_bytes(&self) -> &[u8] {
        &self.bytes[..self.filled_frames * self.frame_bytes]
    }

    /// Vide la période après remise au matériel.
    pub fn clear(&mut self) {
        self.filled_frames = 0;
    }

    /// Vide la période et l'état du convertisseur (déplacement, arrêt).
    pub fn reset(&mut self) {
        self.filled_frames = 0;
        self.converter.reset();
    }
}
