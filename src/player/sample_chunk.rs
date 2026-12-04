//! Bloc d'échantillons qui circule dans le tampon entre le décodage et la sortie, et la
//! description de la piste dont il vient. Les blocs sont recyclés : la sortie rend chaque
//! bloc joué au décodage, qui le remplit à nouveau sans réallouer.

use super::PlaybackChain;
use super::play_queue::QueueItemId;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::tags::Tags;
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
    /// Durée estimée quand elle n'est pas annoncée (affichage seulement).
    pub estimated_frames: Option<u64>,
    pub chain: PlaybackChain,
    /// Flux en direct : pas de déplacement.
    pub live: bool,
}

impl TrackInfo {
    /// Durée affichée, en secondes : annoncée, sinon estimée.
    pub fn duration_seconds(&self) -> Option<f64> {
        self.total_frames.or(self.estimated_frames).map(|frames| frames as f64 / f64::from(self.spec.sample_rate.max(1)))
    }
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
    /// Tags du flux qui changent avec ce bloc (radio Ogg chaînée).
    pub tags: Option<Arc<Tags>>,
}

/// Prolonge chaque plan de `length` valeurs prises au canal source que lui donne `layout`,
/// ou de silence ; `layout` vide : plan pour plan.
fn extend_planes<T: Copy>(planes: &mut [Vec<T>], source: &[Vec<T>], layout: &[Option<usize>], length: usize, silence: T) {
    for (channel, plane) in planes.iter_mut().enumerate() {
        let from = if layout.is_empty() { Some(channel) } else { layout.get(channel).copied().flatten() };
        match from.and_then(|from| source.get(from)) {
            Some(samples) => plane.extend_from_slice(&samples[..length]),
            None => plane.resize(plane.len() + length, silence),
        }
    }
}

impl SampleChunk {
    pub(super) fn empty() -> Self {
        Self { kind: ChunkKind::Audio, generation: 0, epoch: 0, track: None, start_frame: 0, frames: 0, data: ChunkData::Int(Vec::new()), end_of_track: false, tags: None }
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
        self.tags = None;
    }

    /// Ajoute un bloc décodé (même représentation que le format joué) ; `layout` : canal
    /// source de chaque canal joué (voir `expanded_layout`, vide : canaux tels quels).
    pub(super) fn append(&mut self, block: &AudioBlock<'_>, layout: &[Option<usize>]) {
        match (&mut self.data, block.planes) {
            (ChunkData::Int(planes), AudioPlanes::Int(source)) => extend_planes(planes, source, layout, block.frames, 0),
            (ChunkData::Float(planes), AudioPlanes::Float(source)) => extend_planes(planes, source, layout, block.frames, 0.0),
            (ChunkData::Dsd(planes), AudioPlanes::Dsd(source)) => extend_planes(planes, source, &[], block.frames.div_ceil(8), 0x69),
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

    /// Ajoute des flottants déjà traités (`layout` : comme pour `append`).
    pub(super) fn append_float(&mut self, source: &[Vec<f32>], layout: &[Option<usize>]) {
        if let ChunkData::Float(planes) = &mut self.data {
            let frames = source.first().map_or(0, Vec::len);
            extend_planes(planes, source, layout, frames, 0.0);
            self.frames += frames;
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
