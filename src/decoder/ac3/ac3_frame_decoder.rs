//! Décodage d'une unité d'accès : trame indépendante (sous-flux 0) suivie de ses sous-flux
//! dépendants E-AC-3 (jusqu'à 7.1 et au-delà). Les canaux de chaque sous-flux sont placés
//! selon leur emplacement ; un dépendant remplace les emplacements qu'il redéfinit. Aucun
//! downmix : tous les canaux sont rendus, dans l'ordre des masques WAVE.

use super::ac3_header::{Ac3Header, SYNC_HEADER_LEN, parse_sync_header, read_bsi};
use super::ac3_layout::{StreamLocations, output_index};
use super::ac3_substream::{Ac3Substream, SharedTools};
use super::ac3_bit_reader::Ac3BitReader;
use crate::decoder::{AudioSpec, SampleFormat, invalid_data};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

/// Compatibilité FFmpeg, désactivée par défaut : réservée au banc de comparaison.
static FFMPEG_COMPATIBILITY: AtomicBool = AtomicBool::new(false);

/// Active la reproduction d'un défaut de FFmpeg (recouvrement écrasé au premier mélange de
/// transformées longues et courtes) pour vérifier tout le reste échantillon par échantillon.
#[cfg(feature = "compare-symphonia")]
pub fn set_ffmpeg_compatibility(enabled: bool) {
    FFMPEG_COMPATIBILITY.store(enabled, Ordering::Relaxed);
}

fn ffmpeg_compatibility() -> bool {
    FFMPEG_COMPATIBILITY.load(Ordering::Relaxed)
}

/// Sous-flux dépendants pris en charge par sous-flux indépendant (A/52 § E.1.3.1.2).
const MAX_DEPENDENTS: usize = 8;

/// Trames d'une unité d'accès : (début, en-tête) du sous-flux 0 et de ses dépendants.
pub(crate) struct UnitFrames {
    pub frames: [(usize, Ac3Header); MAX_DEPENDENTS + 1],
    pub count: usize,
}

/// Repère les trames d'une unité : la première doit être indépendante ; les sous-flux
/// indépendants 1 à 7 (autres programmes) sont ignorés, comme leurs dépendants.
pub(crate) fn split_unit(unit: &[u8]) -> io::Result<UnitFrames> {
    let mut frames = [(0, Ac3Header::default()); MAX_DEPENDENTS + 1];
    let mut count = 0;
    let mut offset = 0;
    let mut other_program = false;
    while offset + SYNC_HEADER_LEN <= unit.len() {
        let header = parse_sync_header(&unit[offset..]).ok_or_else(|| invalid_data("En-tête AC-3 invalide"))?;
        if offset + header.frame_len > unit.len() {
            return Err(invalid_data("Trame AC-3 tronquée"));
        }
        let independent = header.stream_type != 1;
        if count == 0 {
            if !independent {
                return Err(invalid_data("Sous-flux dépendant sans flux indépendant"));
            }
        } else if independent {
            other_program = header.substream_id != 0;
            if !other_program {
                break;
            }
        }
        if !other_program && count < frames.len() && (count == 0 || header.sample_rate == frames[0].1.sample_rate) {
            frames[count] = (offset, header);
            count += 1;
        }
        offset += header.frame_len;
    }
    if count == 0 {
        return Err(invalid_data("Aucune trame AC-3"));
    }
    Ok(UnitFrames { frames, count })
}

/// Emplacements des canaux codés d'une trame (carte de canaux d'un dépendant comprise).
fn frame_locations(frame: &[u8], header: &Ac3Header) -> io::Result<StreamLocations> {
    let mut reader = Ac3BitReader::new(&frame[..header.frame_len]);
    let bsi = read_bsi(&mut reader, header)?;
    Ok(StreamLocations::new(header.acmod, header.lfe, bsi.channel_map))
}

pub(crate) struct Ac3FrameDecoder {
    tools: SharedTools,
    substreams: Vec<Ac3Substream>,
    spec: AudioSpec,
    mask: u64,
    planes: Vec<Vec<f32>>,
    /// Dernier bloc rendu, répété pour masquer une trame perdue.
    last: Vec<[f32; 256]>,
    /// Part de compression dynamique appliquée (0 : ignorée, défaut ; 1 : complète).
    drc_scale: f32,
    /// Reproduction des défauts de FFmpeg (banc de comparaison), lue à la construction.
    pub(super) ffmpeg_compat: bool,
}

impl Ac3FrameDecoder {
    /// Configuration de sortie déduite d'une première unité d'accès.
    pub(crate) fn from_unit(unit: &[u8]) -> io::Result<Self> {
        let frames = split_unit(unit)?;
        let mut mask = 0;
        for &(offset, header) in &frames.frames[..frames.count] {
            mask |= frame_locations(&unit[offset..], &header)?.mask();
        }
        Ok(Self::new(frames.frames[0].1.sample_rate, mask))
    }

    /// Décodeur de configuration connue : fréquence et masque des emplacements rendus.
    pub(crate) fn new(sample_rate: u32, mask: u64) -> Self {
        let channels = mask.count_ones().max(1) as usize;
        Self {
            tools: SharedTools::new(),
            substreams: (0..=MAX_DEPENDENTS).map(|_| Ac3Substream::new()).collect(),
            spec: AudioSpec {
                sample_rate,
                channels: channels as u16,
                format: SampleFormat::Float,
            },
            mask,
            planes: vec![vec![0.0; 1536]; channels],
            last: vec![[0.0; 256]; channels],
            drc_scale: 0.0,
            ffmpeg_compat: ffmpeg_compatibility(),
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    pub(crate) fn planes(&self) -> &[Vec<f32>] {
        &self.planes
    }

    /// Applique la compression dynamique (dynrng) : 0 l'ignore, 1 l'applique entièrement.
    #[cfg(test)]
    pub(crate) fn set_dynamic_range_scale(&mut self, scale: f32) {
        self.drc_scale = scale.clamp(0.0, 6.0);
    }

    /// Oublie l'état dépendant des trames précédentes.
    pub(crate) fn reset(&mut self) {
        for substream in &mut self.substreams {
            substream.reset();
        }
    }

    /// Masque une unité illisible de `samples` échantillons en répétant le dernier bloc
    /// rendu (comme FFmpeg) ; l'état des sous-flux est conservé.
    pub(crate) fn conceal(&mut self, samples: usize) -> usize {
        let samples = samples.min(1536);
        for (plane, last) in self.planes.iter_mut().zip(&self.last) {
            for block in plane[..samples].chunks_mut(256) {
                block.copy_from_slice(&last[..block.len()]);
            }
        }
        samples
    }

    /// Décode une unité d'accès ; renvoie le nombre d'échantillons par canal produits.
    pub(crate) fn decode(&mut self, unit: &[u8]) -> io::Result<usize> {
        let frames = split_unit(unit)?;
        let samples = frames.frames[0].1.samples();
        // Plans écrits par au moins un sous-flux (bit = rang du plan).
        let mut written = 0u64;
        for (index, &(offset, header)) in frames.frames[..frames.count].iter().enumerate() {
            if header.samples() != samples {
                continue;
            }
            // Emplacements des canaux codés : un dépendant écrase le flux indépendant.
            let locations = frame_locations(&unit[offset..], &header)?;
            let mut map = [None; 6];
            for (target, &location) in map.iter_mut().zip(&locations.locations[..locations.count]) {
                *target = output_index(self.mask, location);
                if let Some(plane) = *target {
                    written |= 1 << plane;
                }
            }
            let substream = &mut self.substreams[index];
            substream.drc_scale = self.drc_scale;
            substream.ffmpeg_compat = self.ffmpeg_compat;
            substream.decode_frame(&unit[offset..], &header, &mut self.tools, &mut self.planes, &map)?;
        }
        // Emplacements annoncés mais absents de cette unité : silence.
        for (index, plane) in self.planes.iter_mut().enumerate() {
            if written & (1 << index) == 0 {
                plane[..samples].fill(0.0);
            }
        }
        for (last, plane) in self.last.iter_mut().zip(&self.planes) {
            last.copy_from_slice(&plane[samples - 256..samples]);
        }
        Ok(samples)
    }
}

#[cfg(test)]
#[path = "ac3_frame_decoder_tests.rs"]
mod tests;
