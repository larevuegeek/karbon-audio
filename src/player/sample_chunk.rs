//! Bloc d'échantillons qui circule dans le tampon entre le décodage et la sortie, et la
//! description de la piste dont il vient. Les blocs sont recyclés : la sortie rend chaque
//! bloc joué au décodage, qui le remplit à nouveau sans réallouer.

use super::play_queue::QueueItemId;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use std::path::PathBuf;
use std::sync::Arc;

/// Piste telle qu'elle est jouée (après conversion éventuelle).
#[derive(Debug)]
pub(super) struct TrackInfo {
    /// Identifiant unique de cette lecture (une entrée répétée en a un nouveau à chaque fois).
    pub id: u64,
    /// Entrée de la file.
    pub item: QueueItemId,
    pub path: PathBuf,
    /// Format joué : celui du fichier, ou flottant à la fréquence de sortie après traitement.
    pub spec: AudioSpec,
    /// Durée en trames jouées.
    pub total_frames: Option<u64>,
    /// Flux en direct : pas de déplacement.
    pub live: bool,
}

/// Plans d'un bloc, dans la représentation du format joué.
pub(super) enum ChunkData {
    Int(Vec<Vec<i32>>),
    Float(Vec<Vec<f32>>),
    Dsd(Vec<Vec<u8>>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ChunkKind {
    Audio,
    /// Plus rien à jouer après les blocs précédents.
    QueueEnd,
}

pub(super) struct SampleChunk {
    pub kind: ChunkKind,
    /// Génération des ordres (lecture, déplacement, arrêt) : un bloc d'une génération passée
    /// est jeté par la sortie.
    pub generation: u64,
    /// Époque de la file : après une modification, les blocs d'une époque passée ne sont
    /// gardés que pour la piste entendue.
    pub epoch: u64,
    pub track: Option<Arc<TrackInfo>>,
    /// Position de la première trame dans la piste (trames jouées).
    pub start_frame: u64,
    pub frames: usize,
    pub data: ChunkData,
    /// Dernier bloc de la piste.
    pub end_of_track: bool,
}

impl SampleChunk {
    pub(super) fn empty() -> Self {
        Self { kind: ChunkKind::Audio, generation: 0, epoch: 0, track: None, start_frame: 0, frames: 0, data: ChunkData::Int(Vec::new()), end_of_track: false }
    }

    /// Prépare le bloc pour une piste : plans de la bonne représentation, vides.
    pub(super) fn reset(&mut self, generation: u64, epoch: u64, track: &Arc<TrackInfo>, start_frame: u64) {
        let channels = usize::from(track.spec.channels);
        fn reuse<T>(planes: &mut Vec<Vec<T>>, channels: usize) {
            planes.resize_with(channels, Vec::new);
            planes.iter_mut().for_each(Vec::clear);
        }
        match (&mut self.data, track.spec.format) {
            (ChunkData::Int(planes), SampleFormat::Int { .. }) => reuse(planes, channels),
            (ChunkData::Float(planes), SampleFormat::Float) => reuse(planes, channels),
            (ChunkData::Dsd(planes), SampleFormat::Dsd) => reuse(planes, channels),
            (data, format) => {
                *data = match format {
                    SampleFormat::Int { .. } => ChunkData::Int(vec![Vec::new(); channels]),
                    SampleFormat::Float => ChunkData::Float(vec![Vec::new(); channels]),
                    SampleFormat::Dsd => ChunkData::Dsd(vec![Vec::new(); channels]),
                }
            }
        }
        self.kind = ChunkKind::Audio;
        self.generation = generation;
        self.epoch = epoch;
        self.track = Some(Arc::clone(track));
        self.start_frame = start_frame;
        self.frames = 0;
        self.end_of_track = false;
    }

    /// Ajoute un bloc décodé (même représentation que le format joué).
    pub(super) fn append(&mut self, block: &AudioBlock<'_>) {
        match (&mut self.data, block.planes) {
            (ChunkData::Int(planes), AudioPlanes::Int(source)) => {
                for (plane, from) in planes.iter_mut().zip(source) {
                    plane.extend_from_slice(&from[..block.frames]);
                }
            }
            (ChunkData::Float(planes), AudioPlanes::Float(source)) => {
                for (plane, from) in planes.iter_mut().zip(source) {
                    plane.extend_from_slice(&from[..block.frames]);
                }
            }
            (ChunkData::Dsd(planes), AudioPlanes::Dsd(source)) => {
                for (plane, from) in planes.iter_mut().zip(source) {
                    plane.extend_from_slice(&from[..block.frames.div_ceil(8)]);
                }
            }
            _ => return,
        }
        self.frames += block.frames;
    }

    /// Planes flottantes (bloc traité).
    pub(super) fn float_planes(&self) -> Option<&[Vec<f32>]> {
        match &self.data {
            ChunkData::Float(planes) => Some(planes),
            _ => None,
        }
    }

    /// Ajoute des flottants déjà traités.
    pub(super) fn append_float(&mut self, source: &[Vec<f32>]) {
        if let ChunkData::Float(planes) = &mut self.data {
            for (plane, from) in planes.iter_mut().zip(source) {
                plane.extend_from_slice(from);
            }
            self.frames += source.first().map_or(0, Vec::len);
        }
    }

    /// Vue du bloc pour la sortie, à partir de `offset`.
    pub(super) fn block(&self) -> Option<AudioBlock<'_>> {
        let spec = self.track.as_ref()?.spec;
        let planes = match &self.data {
            ChunkData::Int(planes) => AudioPlanes::Int(planes),
            ChunkData::Float(planes) => AudioPlanes::Float(planes),
            ChunkData::Dsd(planes) => AudioPlanes::Dsd(planes),
        };
        Some(AudioBlock { spec, frames: self.frames, planes })
    }

    /// Durée du bloc en microsecondes.
    pub(super) fn duration_micros(&self) -> u64 {
        match &self.track {
            Some(track) if track.spec.sample_rate > 0 => self.frames as u64 * 1_000_000 / u64::from(track.spec.sample_rate),
            _ => 0,
        }
    }
}
