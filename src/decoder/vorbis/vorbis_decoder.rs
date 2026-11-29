//! Décodage d'un paquet audio Vorbis (section 4.3) : planchers, résidus, découplage,
//! MDCT inverse, fenêtrage et recouvrement avec le paquet précédent.
//!
//! Comme Symphonia : le premier paquet après une remise à zéro amorce le recouvrement
//! sans rien rendre (mode sans blanc), le paquet suivant rend (n_précédent + n) / 4
//! échantillons. Sortie flottante planaire dans l'ordre des canaux WAVE (G, D, C, LFE, ArG, ArD…),
//! comme les autres décodeurs : le flux Vorbis range le centre en deuxième et le LFE en dernier.

use super::vorbis_bit_reader::VorbisBitReader;
use super::vorbis_codebook::ilog;
use super::vorbis_imdct::VorbisImdct;
use super::vorbis_residue::ResidueScratch;
use super::vorbis_setup::{VorbisIdentification, VorbisSetup, read_vorbis_identification, read_vorbis_setup};
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data};
use std::f64::consts::FRAC_PI_2;
use std::io;

pub(crate) struct VorbisDecoder {
    spec: AudioSpec,
    identification: VorbisIdentification,
    setup: VorbisSetup,
    mode_bits: u32,
    imdct_short: VorbisImdct,
    imdct_long: VorbisImdct,
    /// Pentes montantes des fenêtres (demi-blocs).
    window_short: Vec<f32>,
    window_long: Vec<f32>,
    /// Plancher puis spectre (plancher × résidu) de chaque canal.
    spectra: Vec<Vec<f32>>,
    residues: Vec<Vec<f32>>,
    silent: Vec<bool>,
    /// Second quart central de la dernière MDCT inverse de chaque canal : il porte la
    /// seconde moitié du bloc, non fenêtrée.
    overlap: Vec<Vec<f32>>,
    /// Moitié centrale de la MDCT inverse du canal en cours.
    transformed: Vec<f32>,
    /// Demi-blocs dépliés lors d'un changement de taille de bloc.
    expanded: Vec<f32>,
    residue_scratch: ResidueScratch,
    submap_channels: Vec<usize>,
    output: Vec<Vec<f32>>,
    /// Position WAVE de chaque canal Vorbis.
    wave_position: Vec<usize>,
    /// Taille du bloc précédent, `None` après une remise à zéro.
    previous_long: Option<bool>,
    gapless: bool,
}

/// Pente de fenêtre Vorbis : sin(π/2 · sin²((i + 0,5) / n · π/2)).
fn window_slope(length: usize) -> Vec<f32> {
    (0..length)
        .map(|index| {
            let angle = FRAC_PI_2 * (index as f64 + 0.5) / length as f64;
            (FRAC_PI_2 * angle.sin().powi(2)).sin() as f32
        })
        .collect()
}

impl VorbisDecoder {
    /// Construit le décodeur depuis les paquets d'identification et de configuration.
    pub(crate) fn new(identification: &[u8], setup: &[u8], gapless: bool) -> io::Result<Self> {
        let identification = read_vorbis_identification(identification)?;
        let setup = read_vorbis_setup(setup, &identification)?;
        let channels = usize::from(identification.channels);
        let short = 1usize << identification.short_exponent;
        let long = 1usize << identification.long_exponent;
        let mut residue_scratch = ResidueScratch::default();
        for residue in &setup.residues {
            residue.reserve(&mut residue_scratch, channels, long / 2);
        }
        Ok(Self {
            spec: AudioSpec {
                sample_rate: identification.sample_rate,
                channels: u16::from(identification.channels),
                format: SampleFormat::Float,
            },
            mode_bits: ilog(setup.modes.len() as u32 - 1),
            identification,
            setup,
            imdct_short: VorbisImdct::new(short),
            imdct_long: VorbisImdct::new(long),
            window_short: window_slope(short / 2),
            window_long: window_slope(long / 2),
            spectra: vec![vec![0.0; long / 2]; channels],
            residues: vec![vec![0.0; long / 2]; channels],
            silent: vec![false; channels],
            overlap: vec![vec![0.0; long / 4]; channels],
            transformed: vec![0.0; long / 2],
            expanded: vec![0.0; long],
            residue_scratch,
            submap_channels: Vec::with_capacity(channels),
            output: vec![vec![0.0; long / 2]; channels],
            wave_position: wave_positions(channels),
            previous_long: None,
            gapless,
        })
    }

    pub(crate) fn block_size(&self, long: bool) -> usize {
        1 << if long {
            self.identification.long_exponent
        } else {
            self.identification.short_exponent
        }
    }

    /// Taille de bloc d'un paquet audio (bloc long ?), sans le décoder.
    pub(crate) fn packet_block(&self, packet: &[u8]) -> Option<bool> {
        let mut reader = VorbisBitReader::new(packet);
        if reader.read(1).ok()? != 0 {
            return None;
        }
        let mode = reader.read(self.mode_bits).ok()? as usize;
        self.setup.modes.get(mode).map(|mode| mode.long)
    }

    pub(crate) fn block(&self, frames: usize) -> AudioBlock<'_> {
        AudioBlock {
            spec: self.spec,
            frames,
            planes: AudioPlanes::Float(&self.output),
        }
    }

    /// Décale le début du dernier bloc rendu de `skip` échantillons.
    pub(crate) fn discard_front(&mut self, skip: usize, frames: usize) {
        for plane in &mut self.output {
            plane.copy_within(skip..frames, 0);
        }
    }

    /// Décode un paquet ; renvoie le nombre d'échantillons rendus par canal.
    fn decode_packet(&mut self, packet: &[u8]) -> io::Result<usize> {
        let mut reader = VorbisBitReader::new(packet);
        if reader.read(1)? != 0 {
            return Err(invalid_data("Paquet Vorbis non audio"));
        }
        let mode = reader.read(self.mode_bits)? as usize;
        let Some(&mode) = self.setup.modes.get(mode) else {
            return Err(invalid_data("Mode de paquet Vorbis invalide"));
        };
        if mode.long {
            // Formes des fenêtres voisines : déduites des blocs réellement voisins.
            reader.read(2)?;
        }
        let exponent = if mode.long {
            self.identification.long_exponent
        } else {
            self.identification.short_exponent
        };
        let size = 1usize << exponent;
        let half = size / 2;
        let setup = &self.setup;
        let mapping = &setup.mappings[usize::from(mode.mapping)];

        for (channel, &submap) in mapping.multiplex.iter().enumerate() {
            let (floor, _) = mapping.submaps[usize::from(submap)];
            let spectrum = &mut self.spectra[channel][..half];
            let used =
                setup.floors[usize::from(floor)].decode(&mut reader, &setup.codebooks, exponent, spectrum)?;
            if !used {
                spectrum.fill(0.0);
            }
            self.silent[channel] = !used;
        }
        // Un canal couplé à un canal non silencieux doit être décodé.
        for &(magnitude, angle) in &mapping.couplings {
            let (magnitude, angle) = (usize::from(magnitude), usize::from(angle));
            if self.silent[magnitude] != self.silent[angle] {
                self.silent[magnitude] = false;
                self.silent[angle] = false;
            }
        }
        for (index, &(_, residue)) in mapping.submaps.iter().enumerate() {
            self.submap_channels.clear();
            self.submap_channels.extend(
                mapping
                    .multiplex
                    .iter()
                    .enumerate()
                    .filter(|&(_, &submap)| usize::from(submap) == index)
                    .map(|(channel, _)| channel),
            );
            setup.residues[usize::from(residue)].decode(
                &mut reader,
                &setup.codebooks,
                &self.submap_channels,
                &self.silent,
                &mut self.residues,
                half,
                &mut self.residue_scratch,
            )?;
        }
        // Découplage, du dernier couple au premier (section 4.3.5), puis spectre = plancher ×
        // résidu. Un seul couple (stéréo) : les deux étapes en une passe.
        let single = match mapping.couplings[..] {
            [(magnitude, angle)] => Some((usize::from(magnitude), usize::from(angle))),
            _ => None,
        };
        if let Some((magnitude, angle)) = single {
            // Après la propagation, les deux canaux d'un couple sont silencieux ou non ensemble.
            if !self.silent[magnitude] {
                let (low, high) = self.residues.split_at_mut(magnitude.max(angle));
                let (magnitudes, angles) = if magnitude < angle {
                    (&low[magnitude], &high[0])
                } else {
                    (&high[0], &low[angle])
                };
                let (low, high) = self.spectra.split_at_mut(magnitude.max(angle));
                let (magnitude_spectrum, angle_spectrum) = if magnitude < angle {
                    (&mut low[magnitude], &mut high[0])
                } else {
                    (&mut high[0], &mut low[angle])
                };
                for (((m_out, a_out), &m), &a) in magnitude_spectrum[..half]
                    .iter_mut()
                    .zip(angle_spectrum[..half].iter_mut())
                    .zip(&magnitudes[..half])
                    .zip(&angles[..half])
                {
                    let (new_m, new_a) = uncouple(m, a);
                    *m_out *= new_m;
                    *a_out *= new_a;
                }
            }
        } else {
            for &(magnitude, angle) in mapping.couplings.iter().rev() {
                let (magnitude, angle) = (usize::from(magnitude), usize::from(angle));
                let (low, high) = self.residues.split_at_mut(magnitude.max(angle));
                let (magnitudes, angles) = if magnitude < angle {
                    (&mut low[magnitude], &mut high[0])
                } else {
                    (&mut high[0], &mut low[angle])
                };
                for (m, a) in magnitudes[..half].iter_mut().zip(&mut angles[..half]) {
                    (*m, *a) = uncouple(*m, *a);
                }
            }
        }
        for (channel, spectrum) in self.spectra.iter_mut().enumerate() {
            let fused = single.is_some_and(|(magnitude, angle)| channel == magnitude || channel == angle);
            if !self.silent[channel] && !fused {
                for (value, &residue) in spectrum[..half].iter_mut().zip(&self.residues[channel][..half]) {
                    *value *= residue;
                }
            }
        }

        let frames = self.synthesize(mode.long);
        self.previous_long = Some(mode.long);
        Ok(frames)
    }

    /// MDCT inverse, fenêtrage et recouvrement de chaque canal.
    ///
    /// Seule la moitié centrale de la MDCT inverse est calculée : son premier quart donne la
    /// première moitié du bloc (au signe et à l'ordre près), son second quart la seconde
    /// moitié, conservée pour le recouvrement suivant.
    fn synthesize(&mut self, long: bool) -> usize {
        let previous = self.previous_long.unwrap_or(long);
        let short_size = self.block_size(false);
        let long_size = self.block_size(true);
        let size = if long { long_size } else { short_size };
        let previous_size = if previous { long_size } else { short_size };
        let (half, quarter) = (size / 2, size / 4);
        let frames = (previous_size + size) / 4;
        let emit = !(self.gapless && self.previous_long.is_none());
        let imdct = if long {
            &mut self.imdct_long
        } else {
            &mut self.imdct_short
        };
        let window = if long && previous {
            &self.window_long
        } else {
            &self.window_short
        };
        let middle = &mut self.transformed[..half];
        for channel in 0..self.spectra.len() {
            if self.silent[channel] {
                middle.fill(0.0);
            } else {
                imdct.transform(&self.spectra[channel][..half], middle);
            }
            let (first, second) = middle.split_at(quarter);
            let overlap = &mut self.overlap[channel];
            if emit {
                let output = &mut self.output[self.wave_position[channel]];
                if previous == long {
                    overlap_add_mirrored(&mut output[..half], &overlap[..quarter], first, window);
                } else {
                    // Changement de taille : demi-blocs dépliés, puis recouvrement court.
                    let (previous_half, current_half) = self.expanded.split_at_mut(long_size / 2);
                    let previous_half = &mut previous_half[..previous_size / 2];
                    unfold_second(&overlap[..previous_size / 4], previous_half);
                    let current_half = &mut current_half[..half];
                    unfold_first(first, current_half);
                    let start = (long_size - short_size) / 4;
                    let end = start + short_size / 2;
                    if previous {
                        // Bloc long puis court : partie plate du bloc long, puis recouvrement.
                        output[..start].copy_from_slice(&previous_half[..start]);
                        overlap_add(
                            &mut output[start..end],
                            &previous_half[start..end],
                            current_half,
                            window,
                        );
                    } else {
                        // Bloc court puis long : recouvrement, puis partie plate du bloc long.
                        overlap_add(
                            &mut output[..short_size / 2],
                            previous_half,
                            &current_half[start..end],
                            window,
                        );
                        output[short_size / 2..frames].copy_from_slice(&current_half[end..]);
                    }
                }
            }
            overlap[..quarter].copy_from_slice(second);
        }
        if emit { frames } else { 0 }
    }
}

/// Première moitié du bloc depuis le premier quart central F : -F renversé, puis F.
/// Position WAVE de chaque canal Vorbis (spécification Vorbis I, section 4.3.9).
fn wave_positions(channels: usize) -> Vec<usize> {
    match channels {
        // Vorbis : G, C, D → WAVE : G, D, C.
        3 => vec![0, 2, 1],
        // G, C, D, ArG, ArD.
        5 => vec![0, 2, 1, 3, 4],
        // G, C, D, ArG, ArD, LFE.
        6 => vec![0, 2, 1, 4, 5, 3],
        // G, C, D, CôtéG, CôtéD, ArC, LFE.
        7 => vec![0, 2, 1, 5, 6, 4, 3],
        // G, C, D, CôtéG, CôtéD, ArG, ArD, LFE.
        8 => vec![0, 2, 1, 6, 7, 4, 5, 3],
        _ => (0..channels).collect(),
    }
}

fn unfold_first(first: &[f32], output: &mut [f32]) {
    let (outer, inner) = output.split_at_mut(first.len());
    for (value, &source) in outer.iter_mut().zip(first.iter().rev()) {
        *value = -source;
    }
    inner.copy_from_slice(first);
}

/// Seconde moitié du bloc depuis le second quart central O : O, puis O renversé.
fn unfold_second(second: &[f32], output: &mut [f32]) {
    let (inner, outer) = output.split_at_mut(second.len());
    inner.copy_from_slice(second);
    for (value, &source) in outer.iter_mut().zip(second.iter().rev()) {
        *value = source;
    }
}

/// Recouvrement de deux blocs de même taille, directement depuis les quarts centraux :
/// fin du précédent (dépliée de `previous`) et début du courant (dépliée de `first`).
#[inline(always)]
fn overlap_add_mirrored(output: &mut [f32], previous: &[f32], first: &[f32], window: &[f32]) {
    let quarter = first.len();
    let (output_low, output_high) = output.split_at_mut(quarter);
    let (window_low, window_high) = window[..2 * quarter].split_at(quarter);
    for ((((output, &previous), &current), &rising), &falling) in output_low
        .iter_mut()
        .zip(previous)
        .zip(first.iter().rev())
        .zip(window_low)
        .zip(window_high.iter().rev())
    {
        *output = previous * falling + -current * rising;
    }
    for ((((output, &previous), &current), &rising), &falling) in output_high
        .iter_mut()
        .zip(previous.iter().rev())
        .zip(first)
        .zip(window_high)
        .zip(window_low.iter().rev())
    {
        *output = previous * falling + current * rising;
    }
}

/// Découplage magnitude/angle, sans branche : d = ±a selon le signe de m ; a > 0 garde la
/// magnitude, sinon l'angle reçoit l'ancienne magnitude.
#[inline(always)]
fn uncouple(m: f32, a: f32) -> (f32, f32) {
    let d = if m > 0.0 { a } else { -a };
    if a > 0.0 { (m, m - d) } else { (m + d, m) }
}

/// Recouvrement : fin du bloc précédent (pente descendante) plus début du bloc courant.
#[inline(always)]
fn overlap_add(output: &mut [f32], previous: &[f32], current: &[f32], window: &[f32]) {
    let length = output.len();
    for ((((output, &previous), &current), &rising), &falling) in output
        .iter_mut()
        .zip(&previous[..length])
        .zip(&current[..length])
        .zip(&window[..length])
        .zip(window[..length].iter().rev())
    {
        *output = previous * falling + current * rising;
    }
}

impl PacketDecoder for VorbisDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frames = self.decode_packet(packet)?;
        Ok(self.block(frames))
    }

    fn reset(&mut self) {
        for overlap in &mut self.overlap {
            overlap.fill(0.0);
        }
        self.previous_long = None;
    }
}

#[cfg(test)]
#[path = "vorbis_decoder_tests.rs"]
mod tests;
