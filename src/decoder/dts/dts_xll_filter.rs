//! Reconstruction XLL (ETSI TS 102 114, 8.5 et 8.6), en entiers comme le décodeur de
//! référence : prédiction fixe ou adaptative inverse, décorrélation par paires et retour à
//! l'ordre d'origine des canaux, ajout du Core (réduit à la largeur des MSB) aux canaux qui en
//! sont le résidu, assemblage MSB/LSB, retrait des mixages hiérarchiques incorporés, puis
//! recombinaison des deux bandes de fréquence (192 kHz).
//!
//! Reprise (premier paquet décodé, ou synchronisation XLL perdue) : comme le décodeur de
//! référence, le paquet rend le Core seul pour les canaux qui en ont un et du silence pour
//! les autres, sans retrait des mixages, ce qui évite un saut au raccord.

use super::dts_speakers::{SPEAKER_COUNT, SPEAKER_LS, SPEAKER_LSS, SPEAKER_RS, SPEAKER_RSS};
use super::dts_xll::{XllDecoder, mul};
use super::dts_xll_chset::{HISTORY, XllChannelSet};
use super::dts_xll_tables::BAND_COEFFICIENTS;
use crate::decoder::invalid_data;
use std::io;

/// Sortie entière du Core synthétisée pour l'XLL, par haut-parleur DTS.
pub(super) struct CoreOutput<'a> {
    pub mask: u32,
    pub planes: &'a [Vec<i32>],
    pub plane_of: &'a [Option<usize>; SPEAKER_COUNT],
    pub sample_rate: u32,
    pub samples: usize,
}

impl CoreOutput<'_> {
    /// Plan du Core d'un haut-parleur XLL : le même, ou Ls/Rs pour Lss/Rss.
    fn plane(&self, speaker: usize) -> Option<usize> {
        let has = |speaker: usize| self.mask & (1 << speaker) != 0;
        let speaker = if has(speaker) {
            speaker
        } else if speaker == SPEAKER_LSS && has(SPEAKER_LS) {
            SPEAKER_LS
        } else if speaker == SPEAKER_RSS && has(SPEAKER_RS) {
            SPEAKER_RS
        } else {
            return None;
        };
        self.plane_of[speaker]
    }
}

/// Origine de chaque haut-parleur reconstruit : ensemble, canal, bandes recombinées ou non.
#[derive(Debug, Clone, Copy)]
struct Source {
    chset: usize,
    channel: usize,
}

pub(super) struct XllOutput {
    sources: [Option<Source>; SPEAKER_COUNT],
    pub mask: u32,
    pub sample_rate: u32,
    pub samples: usize,
    /// Décalage vers la largeur de stockage et largeur de stockage.
    pub shift: u32,
    pub storage_bits: u32,
    /// Bandes recombinées : `[ensemble][canal]`, 2 × échantillons de trame.
    assembled: Vec<Vec<Vec<i32>>>,
}

impl XllOutput {
    pub(super) fn new() -> Self {
        Self {
            sources: [None; SPEAKER_COUNT],
            mask: 0,
            sample_rate: 0,
            samples: 0,
            shift: 0,
            storage_bits: 0,
            assembled: Vec::new(),
        }
    }

    /// Échantillons reconstruits d'un haut-parleur (avant mise à la largeur de stockage).
    pub(super) fn speaker<'a>(
        &'a self,
        decoder: &'a XllDecoder,
        speaker: usize,
    ) -> Option<&'a [i32]> {
        let source = self.sources.get(speaker).copied().flatten()?;
        if decoder.band_count > 1 {
            self.assembled
                .get(source.chset)?
                .get(source.channel)
                .map(|plane| &plane[..self.samples])
        } else {
            decoder.chsets[source.chset].bands[0]
                .msb
                .get(source.channel)
                .map(|plane| &plane[HISTORY..HISTORY + self.samples])
        }
    }
}

impl XllDecoder {
    /// Reconstruit la trame lue ; `core` est la sortie entière du Core du même paquet.
    pub(super) fn filter(
        &mut self,
        core: Option<&CoreOutput>,
        recovery: bool,
        output: &mut XllOutput,
    ) -> io::Result<()> {
        if recovery {
            for index in 0..self.chset_count {
                if index < self.active_chsets {
                    self.force_lossy(index, core);
                }
                if !self.chsets[index].primary {
                    self.chsets[index].downmix_embedded = false;
                }
            }
            self.scalable_lsbs = false;
            self.fixed_lsb_width = 0;
        }
        let frame_samples = self.frame_samples;
        let mut mask = 0;
        output.sources = [None; SPEAKER_COUNT];
        for index in 0..self.active_chsets {
            filter_band(&mut self.chsets[index], 0, frame_samples);
            if !self.chsets[index].is_standalone() {
                self.combine_residual(index, core)?;
            }
            if self.scalable_lsbs {
                assemble_lsbs(
                    &mut self.chsets[index],
                    0,
                    self.fixed_lsb_width,
                    frame_samples,
                );
            }
            let chset = &mut self.chsets[index];
            if chset.band_count > 1 {
                filter_band(chset, 1, frame_samples);
                assemble_lsbs(chset, 1, self.fixed_lsb_width, frame_samples);
            }
            mask |= chset.mask;
            for channel in 0..chset.channels {
                let speaker = usize::from(chset.remap[channel]);
                if speaker < SPEAKER_COUNT {
                    output.sources[speaker] = Some(Source {
                        chset: index,
                        channel,
                    });
                }
            }
        }
        for index in 1..self.chset_count {
            if !self.chsets[index].is_hierarchical_downmix() {
                continue;
            }
            for band in 0..self.chsets[index].band_count {
                if self.chsets[index].bands[band].downmix_embedded {
                    self.undo_downmix(index, band);
                }
            }
        }
        if self.band_count > 1 {
            output
                .assembled
                .resize_with(self.active_chsets.max(output.assembled.len()), Vec::new);
            for index in 0..self.active_chsets {
                assemble_bands(
                    &mut self.chsets[index],
                    &mut output.assembled[index],
                    frame_samples,
                );
            }
        }
        let first = &self.chsets[0];
        output.mask = mask;
        output.sample_rate = first.frequency << (self.band_count - 1);
        output.samples = frame_samples << (self.band_count - 1);
        output.shift = first.storage_bits - first.pcm_bits;
        output.storage_bits = first.storage_bits;
        Ok(())
    }

    /// Reprise : données de bande effacées, canaux résiduels remplacés par le Core.
    fn force_lossy(&mut self, index: usize, core: Option<&CoreOutput>) {
        let segment_samples = self.segment_samples;
        let chset = &mut self.chsets[index];
        for band in 0..chset.band_count {
            chset.clear_band(band, None, segment_samples);
        }
        for channel in 0..chset.channels {
            if chset.residual_encode & (1 << channel) == 0 {
                continue;
            }
            let mapped =
                core.is_some_and(|core| core.plane(usize::from(chset.remap[channel])).is_some());
            if mapped {
                chset.residual_encode &= !(1 << channel);
            }
        }
    }

    /// Ajoute le Core, ramené à la largeur des MSB, aux canaux résiduels de l'ensemble.
    fn combine_residual(&mut self, index: usize, core: Option<&CoreOutput>) -> io::Result<()> {
        let core = core.ok_or_else(|| invalid_data("Canaux XLL résiduels sans Core"))?;
        let frame_samples = self.frame_samples;
        let chset = &self.chsets[index];
        if chset.frequency != core.sample_rate {
            return Err(invalid_data("Fréquences du Core et de l'XLL différentes"));
        }
        if frame_samples != core.samples {
            return Err(invalid_data("Durées du Core et de l'XLL différentes"));
        }
        // Ensemble mixé dans celui-ci : l'échelle incorporée au Core est retirée d'abord.
        let next = self.next_hierarchical_downmix(index);
        let fixed_lsb_width = self.fixed_lsb_width;
        let (low, high) = self.chsets.split_at_mut(index + 1);
        let chset = &mut low[index];
        let next = next.map(|next| &high[next - index - 1]);
        for channel in 0..chset.channels {
            if chset.residual_encode & (1 << channel) != 0 {
                continue;
            }
            let plane = core
                .plane(usize::from(chset.remap[channel]))
                .ok_or_else(|| invalid_data("Canal XLL résiduel sans canal du Core"))?;
            let shift =
                24 - chset.pcm_bits as i32 + chset.lsb_width(fixed_lsb_width, 0, channel) as i32;
            if !(0..=24).contains(&shift) {
                return Err(invalid_data("Décalage du Core XLL invalide"));
            }
            let shift = shift as u32;
            let round = if shift > 0 { 1 << (shift - 1) } else { 0 };
            let source = &core.planes[plane][..frame_samples];
            let target = &mut chset.bands[0].msb[channel][HISTORY..HISTORY + frame_samples];
            if let Some(next) = next {
                let inverse = next
                    .downmix_scale_inverse
                    .get(chset.hierarchy_offset + channel)
                    .copied()
                    .unwrap_or(0);
                for (value, &sample) in target.iter_mut().zip(source) {
                    let scaled = mul(sample, inverse, 16).wrapping_add(round) >> shift;
                    *value = value.wrapping_add(clip23(scaled));
                }
            } else {
                for (value, &sample) in target.iter_mut().zip(source) {
                    *value = value.wrapping_add(sample.wrapping_add(round) >> shift);
                }
            }
        }
        Ok(())
    }

    /// Retire de chaque ensemble hiérarchique précédent la contribution de l'ensemble `index`.
    fn undo_downmix(&mut self, index: usize, band: usize) {
        let frame_samples = self.frame_samples;
        let (low, high) = self.chsets.split_at_mut(index);
        let mixed = &high[0];
        let mut coefficients = mixed.downmix.iter();
        let mut channels = 0;
        for target in low.iter_mut().take(self.active_chsets) {
            if !target.hierarchical {
                continue;
            }
            for channel in 0..target.channels {
                for source in 0..mixed.channels {
                    let coefficient = coefficients.next().copied().unwrap_or(0);
                    if coefficient == 0 {
                        continue;
                    }
                    let from = &mixed.bands[band].msb[source][HISTORY..HISTORY + frame_samples];
                    let to = &mut target.bands[band].msb[channel][HISTORY..HISTORY + frame_samples];
                    for (value, &sample) in to.iter_mut().zip(from) {
                        *value = value.wrapping_sub(mul(sample, coefficient, 15));
                    }
                    if band > 0 {
                        let from = mixed.decimator_history[source];
                        for (value, &sample) in
                            target.decimator_history[channel].iter_mut().zip(&from)
                        {
                            *value = value.wrapping_sub(mul(sample, coefficient, 15));
                        }
                    }
                }
            }
            channels += target.channels;
            if channels >= mixed.hierarchy_offset {
                break;
            }
        }
    }
}

#[inline(always)]
fn clip23(value: i32) -> i32 {
    value.clamp(-(1 << 23), (1 << 23) - 1)
}

/// Prédiction inverse puis décorrélation inverse d'une bande.
fn filter_band(chset: &mut XllChannelSet, band_index: usize, samples: usize) {
    let channels = chset.channels;
    let band = &mut chset.bands[band_index];
    for channel in 0..channels {
        let buffer = &mut band.msb[channel][HISTORY..HISTORY + samples];
        let order = usize::from(band.adaptive_order[channel]);
        if order > 0 {
            // Réflexion → forme directe (8.5.4).
            let mut coefficients = [0i32; 16];
            for j in 0..order {
                let reflection = band.reflection[channel][j];
                for k in 0..(j + 1) / 2 {
                    let first = coefficients[k];
                    let second = coefficients[j - k - 1];
                    coefficients[k] = first.wrapping_add(mul(reflection, second, 16));
                    coefficients[j - k - 1] = second.wrapping_add(mul(reflection, first, 16));
                }
                coefficients[j] = reflection;
            }
            for j in 0..samples.saturating_sub(order) {
                let mut error = 0i64;
                for k in 0..order {
                    error += i64::from(buffer[j + k]) * i64::from(coefficients[order - k - 1]);
                }
                let prediction = clip23(((error + (1 << 15)) >> 16) as i32);
                buffer[j + order] = buffer[j + order].wrapping_sub(prediction);
            }
        } else {
            for _ in 0..band.fixed_order[channel] {
                for k in 1..samples {
                    buffer[k] = buffer[k].wrapping_add(buffer[k - 1]);
                }
            }
        }
    }
    if band.decorrelation {
        for pair in 0..channels / 2 {
            let coefficient = band.decorrelation_coefficients[pair];
            if coefficient == 0 {
                continue;
            }
            let (left, right) = band.msb.split_at_mut(2 * pair + 1);
            let basis = &left[2 * pair][HISTORY..HISTORY + samples];
            for (value, &sample) in right[0][HISTORY..HISTORY + samples].iter_mut().zip(basis) {
                let product = (sample.wrapping_mul(coefficient)).wrapping_add(4) >> 3;
                *value = value.wrapping_add(product);
            }
        }
        // Ordre d'origine : le canal codé i devient le canal original_order[i] (une
        // permutation, vérifiée à la lecture de l'en-tête).
        let mut coded: [Vec<i32>; 16] = Default::default();
        for (index, plane) in coded.iter_mut().enumerate().take(channels) {
            *plane = std::mem::take(&mut band.msb[index]);
        }
        for (index, plane) in coded.iter_mut().enumerate().take(channels) {
            band.msb[usize::from(band.original_order[index])] = std::mem::take(plane);
        }
    }
}

/// 8.6.1 : MSB décalés de la largeur LSB, plus les LSB.
fn assemble_lsbs(
    chset: &mut XllChannelSet,
    band_index: usize,
    fixed_lsb_width: u32,
    samples: usize,
) {
    for channel in 0..chset.channels {
        let shift = chset.lsb_width(fixed_lsb_width, band_index, channel);
        if shift == 0 {
            continue;
        }
        let band = &mut chset.bands[band_index];
        let msb = &mut band.msb[channel][HISTORY..HISTORY + samples];
        if band.scalable_lsbs[channel] > 0 {
            let adjust = u32::from(band.bit_width_adjust[channel]);
            let lsb = &band.lsb[channel][..samples];
            for (value, &low) in msb.iter_mut().zip(lsb) {
                *value = value
                    .wrapping_shl(shift)
                    .wrapping_add(low.wrapping_shl(adjust));
            }
        } else {
            for value in msb.iter_mut() {
                *value = value.wrapping_shl(shift);
            }
        }
    }
}

/// Recombinaison des bandes 0 et 1 : treillis de 4 étages Q22 puis 8 étages Q23 décalés d'un
/// échantillon, sortie entrelacée (bande 1, bande 0 retardée de 7).
fn assemble_bands(chset: &mut XllChannelSet, output: &mut Vec<Vec<i32>>, samples: usize) {
    let channels = chset.channels;
    output.resize_with(channels.max(output.len()), Vec::new);
    let [band0, band1] = &mut chset.bands;
    for channel in 0..channels {
        let low = &mut band0.msb[channel];
        let high = &mut band1.msb[channel];
        for index in 1..HISTORY {
            low[index] = chset.decimator_history[channel][index];
        }
        let c = &BAND_COEFFICIENTS;
        // `low[HISTORY + n]` est l'échantillon n de la bande 0, `high[HISTORY + n]` de la 1.
        lattice(low, HISTORY, high, HISTORY, c[0], 22, samples);
        lattice(high, HISTORY, low, HISTORY, c[1], 22, samples);
        lattice(low, HISTORY, high, HISTORY, c[2], 22, samples);
        lattice(high, HISTORY, low, HISTORY, c[3], 22, samples);
        for stage in 0..8 {
            let start = HISTORY - stage;
            lattice(low, start, high, HISTORY, c[stage + 4], 23, samples);
            lattice(high, HISTORY, low, start, c[stage + 12], 23, samples);
            lattice(low, start, high, HISTORY, c[stage + 4], 23, samples);
        }
        let plane = &mut output[channel];
        plane.resize(2 * samples, 0);
        for n in 0..samples {
            plane[2 * n] = high[HISTORY + n];
            plane[2 * n + 1] = low[HISTORY - 7 + n];
        }
    }
}

/// `target[t + n] −= coefficient · source[s + n] / 2^bits`, n < samples.
fn lattice(
    target: &mut [i32],
    target_start: usize,
    source: &[i32],
    source_start: usize,
    coefficient: i32,
    bits: u32,
    samples: usize,
) {
    let source = &source[source_start..source_start + samples];
    for (value, &sample) in target[target_start..target_start + samples]
        .iter_mut()
        .zip(source)
    {
        *value = value.wrapping_sub(mul(sample, coefficient, bits));
    }
}
