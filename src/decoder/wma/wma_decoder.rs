//! Décodeur d'un fichier ASF/WMA : objets média du lecteur de conteneur découpés en paquets
//! de `block_align` octets, décodés par la variante WMA du flux. Les décodeurs de paquets sont
//! dans le crate `karbon-audio-lgpl` (feature `wma`) ; ce module fait le lien.
//!
//! Comme FFmpeg (référence de fait), le retard du décodeur (`delay`) est retiré au début du
//! flux et les échantillons retenus sont rendus en fin de flux.
//!
//! Positions exactes : au premier déplacement, une instance de comptage parcourt tout le flux
//! (en-têtes seulement) et note la position de fin de chaque paquet en décodage continu. Après
//! `reset`, un décodeur ne perd que des trames de tête : la position d'un bloc est donc la fin
//! de son paquet moins sa longueur. Sans comptage possible, le déplacement repart du début.

use crate::decoder::{
    AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, ReadSeek, SampleFormat,
};
use crate::source::format::asf::{AsfAudioStream, AsfReader};
use karbon_audio_lgpl::audio as lgpl;
use karbon_audio_lgpl::wma::{WmaPacketDecoder, WmaStream, make_wma_decoder};
use std::io;

/// Paramètres du flux pour les décodeurs de karbon-audio-lgpl.
pub(crate) fn wma_stream(stream: &AsfAudioStream) -> WmaStream {
    WmaStream {
        format_tag: stream.format_tag,
        channels: stream.channels,
        sample_rate: stream.sample_rate,
        bytes_per_second: stream.bytes_per_second,
        block_align: stream.block_align,
        bits_per_sample: stream.bits_per_sample,
        extra: stream.extra.clone(),
    }
}

fn audio_spec(spec: lgpl::AudioSpec) -> AudioSpec {
    AudioSpec {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        format: match spec.format {
            lgpl::SampleFormat::Int { bits } => SampleFormat::Int { bits },
            lgpl::SampleFormat::Float => SampleFormat::Float,
        },
    }
}

fn audio_planes(planes: lgpl::AudioPlanes<'_>) -> AudioPlanes<'_> {
    match planes {
        lgpl::AudioPlanes::Int(planes) => AudioPlanes::Int(planes),
        lgpl::AudioPlanes::Float(planes) => AudioPlanes::Float(planes),
    }
}

/// Positions des paquets en décodage continu (échantillons bruts, retard compris).
struct SeekIndex {
    /// Fin de chaque paquet, dans l'ordre du flux.
    chunk_ends: Vec<u64>,
    /// Premier objet commençant dans chaque paquet ASF : (paquet ASF, premier paquet WMA).
    objects: Vec<(u64, usize)>,
}

impl SeekIndex {
    fn chunk_start(&self, chunk: usize) -> u64 {
        chunk.checked_sub(1).map_or(0, |previous| self.chunk_ends[previous])
    }
}

pub struct WmaDecoder {
    reader: AsfReader,
    stream: WmaStream,
    decoder: Box<dyn WmaPacketDecoder>,
    spec: AudioSpec,
    block_align: usize,
    /// Taille de l'objet média courant et position du prochain paquet dans l'objet.
    object_len: usize,
    chunk: usize,
    /// Rang du prochain paquet WMA dans le flux (positions de l'index).
    chunk_index: usize,
    /// Échantillons encore à retirer avant de rendre la sortie.
    skip: u64,
    /// Bloc déjà décodé par `seek`, à rendre au prochain appel.
    pending: Option<usize>,
    total: Option<u64>,
    finished: bool,
    /// `None` : pas encore construit ; `Some(None)` : comptage impossible.
    index: Option<Option<SeekIndex>>,
    /// Tampons des blocs entamés par le début : alloués une fois, réutilisés.
    trimmed_int: Vec<Vec<i32>>,
    trimmed_float: Vec<Vec<f32>>,
    decode_errors: u64,
}

impl WmaDecoder {
    #[cfg(test)]
    pub fn open(path: impl AsRef<std::path::Path>, options: DecoderOptions) -> io::Result<Self> {
        Self::from_source(Box::new(std::fs::File::open(path)?), options)
    }

    pub fn from_source(source: Box<dyn ReadSeek>, _options: DecoderOptions) -> io::Result<Self> {
        let reader = AsfReader::open(source)?;
        let stream = wma_stream(&reader.header().audio);
        let decoder = make_wma_decoder(&stream)?;
        let spec = audio_spec(decoder.spec());
        let channels = usize::from(spec.channels);
        let header = reader.header();
        // Durée annoncée (préchargement retiré), arrondie à la trame ; exacte après indexation.
        let duration = (header.play_duration / 10_000).saturating_sub(header.preroll);
        let frame_len = decoder.frame_len().max(1);
        let raw = duration * u64::from(spec.sample_rate) / 1000;
        let total = (header.play_duration > 0).then(|| (raw + frame_len / 2) / frame_len * frame_len);
        Ok(Self {
            block_align: usize::from(stream.block_align).max(1),
            skip: decoder.delay(),
            reader,
            stream,
            decoder,
            spec,
            object_len: 0,
            chunk: 0,
            chunk_index: 0,
            pending: None,
            total,
            finished: false,
            index: None,
            trimmed_int: vec![Vec::new(); channels],
            trimmed_float: vec![Vec::new(); channels],
            decode_errors: 0,
        })
    }

    /// Paquets ignorés car indécodables (corrompus).
    #[cfg(test)]
    pub fn decode_errors(&self) -> u64 {
        self.decode_errors
    }

    /// Décode le paquet suivant ; rend ses échantillons et la fin de son paquet dans l'index,
    /// ou `None` à la fin du flux.
    fn decode_next(&mut self) -> io::Result<Option<(usize, usize)>> {
        loop {
            if self.finished {
                return Ok(None);
            }
            let chunk_index = self.chunk_index;
            let result = if self.chunk < self.object_len {
                // Un reste plus court qu'un paquet est transmis aussi : WMA Lossless le décode,
                // v1/v2 le refusent (comme FFmpeg).
                let start = self.chunk;
                let end = (start + self.block_align).min(self.object_len);
                self.chunk = end;
                self.chunk_index += 1;
                let packet = &self.reader.last_object()[start..end];
                self.decoder.decode(packet).map(|block| block.frames)
            } else {
                match self.reader.next_object()? {
                    Some(object) => {
                        self.object_len = object.data.len();
                        self.chunk = 0;
                        continue;
                    }
                    None => {
                        self.finished = true;
                        self.chunk_index += 1;
                        self.decoder.decode(&[]).map(|block| block.frames)
                    }
                }
            };
            match result {
                Ok(frames) => return Ok(Some((frames, chunk_index))),
                // Paquet corrompu : ignoré, comme le fait FFmpeg.
                Err(_) => self.decode_errors += 1,
            }
        }
    }

    /// Parcours de comptage de tout le flux ; `None` si la variante ne sait pas compter.
    fn build_index(&mut self) -> io::Result<Option<SeekIndex>> {
        let mut counter = make_wma_decoder(&self.stream)?;
        let mut index = SeekIndex {
            chunk_ends: Vec::new(),
            objects: Vec::new(),
        };
        let mut position = 0u64;
        self.reader.seek_to_packet(0);
        let mut last_packet = None;
        while let Some(object) = self.reader.next_object()? {
            if last_packet != Some(object.packet) {
                last_packet = Some(object.packet);
                index.objects.push((object.packet, index.chunk_ends.len()));
            }
            for packet in object.data.chunks(self.block_align) {
                let Some(count) = counter.count_packet(packet) else {
                    return Ok(None);
                };
                position += count;
                index.chunk_ends.push(position);
            }
        }
        let Some(count) = counter.count_packet(&[]) else {
            return Ok(None);
        };
        index.chunk_ends.push(position + count);
        Ok(Some(index))
    }

    /// Reprise au début du flux avec un décodeur neuf : sortie identique à l'ouverture.
    fn restart(&mut self, raw_target: u64) -> io::Result<()> {
        self.decoder = make_wma_decoder(&self.stream)?;
        self.reader.seek_to_packet(0);
        self.object_len = 0;
        self.chunk = 0;
        self.chunk_index = 0;
        self.finished = false;
        self.pending = None;
        self.skip = raw_target;
        Ok(())
    }

    /// Reprise à l'objet `object` de l'index ; rend `true` si le premier bloc rendu commence
    /// assez tôt pour atteindre exactement `raw_target`.
    fn resume_at(&mut self, object: usize, raw_target: u64) -> io::Result<bool> {
        let Some(Some(index)) = &self.index else {
            return Ok(false);
        };
        let (packet, first_chunk) = index.objects[object];
        self.reader.seek_to_packet(packet);
        self.decoder.reset();
        self.object_len = 0;
        self.chunk = 0;
        self.chunk_index = first_chunk;
        self.finished = false;
        self.pending = None;
        let preroll = self.decoder.seek_preroll();
        while let Some((frames, chunk)) = self.decode_next()? {
            if frames == 0 {
                continue;
            }
            let Some(Some(index)) = &self.index else {
                return Ok(false);
            };
            let Some(&end) = index.chunk_ends.get(chunk) else {
                return Ok(false);
            };
            let start = end.saturating_sub(frames as u64);
            if start + preroll > raw_target {
                return Ok(false);
            }
            self.skip = raw_target - start;
            self.pending = Some(frames);
            return Ok(true);
        }
        // Fin du flux sans sortie : réussite seulement si la cible est au-delà de la fin.
        let end = match &self.index {
            Some(Some(index)) => index.chunk_ends.last().copied().unwrap_or(0),
            _ => 0,
        };
        self.skip = 0;
        Ok(raw_target >= end)
    }

    /// Retire le début (`skip`) d'un bloc de `frames` échantillons ; `None` s'il est entièrement retiré.
    fn trim(&mut self, frames: usize) -> io::Result<Option<AudioBlock<'_>>> {
        if frames as u64 <= self.skip {
            self.skip -= frames as u64;
            return Ok(None);
        }
        let from = self.skip as usize;
        self.skip = 0;
        let planes = self.decoder.output();
        if from == 0 {
            return Ok(Some(AudioBlock {
                spec: self.spec,
                frames,
                planes: audio_planes(planes),
            }));
        }
        let planes = match planes {
            lgpl::AudioPlanes::Int(planes) => {
                copy_planes(planes, &mut self.trimmed_int, from, frames);
                AudioPlanes::Int(&self.trimmed_int)
            }
            lgpl::AudioPlanes::Float(planes) => {
                copy_planes(planes, &mut self.trimmed_float, from, frames);
                AudioPlanes::Float(&self.trimmed_float)
            }
        };
        Ok(Some(AudioBlock {
            spec: self.spec,
            frames: frames - from,
            planes,
        }))
    }
}

/// Copie les échantillons [from, to) des plans d'un bloc.
fn copy_planes<T: Copy>(source: &[Vec<T>], target: &mut [Vec<T>], from: usize, to: usize) {
    for (target, source) in target.iter_mut().zip(source) {
        target.clear();
        target.extend_from_slice(&source[from..to]);
    }
}

impl AudioDecoder for WmaDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.total
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let frames = loop {
            let frames = match self.pending.take() {
                Some(frames) => frames,
                None => match self.decode_next()? {
                    Some((frames, _)) => frames,
                    None => return Ok(None),
                },
            };
            if frames as u64 > self.skip {
                break frames;
            }
            self.skip -= frames as u64;
        };
        self.trim(frames)
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        if self.index.is_none() {
            let index = self.build_index()?;
            if let Some(index) = &index {
                let end = index.chunk_ends.last().copied().unwrap_or(0);
                self.total = Some(end.saturating_sub(self.decoder.delay()));
            }
            self.index = Some(index);
        }
        let target = match self.total {
            Some(total) if self.index.as_ref().is_some_and(Option::is_some) => frame.min(total),
            _ => frame,
        };
        let raw_target = target + self.decoder.delay();
        let margin = self.decoder.reset_loss() + self.decoder.seek_preroll() + self.decoder.frame_len();
        let mut limit = raw_target.saturating_sub(margin);
        let objects = match &self.index {
            Some(Some(index)) => index
                .objects
                .iter()
                .map(|&(_, chunk)| index.chunk_start(chunk))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        // Objet le plus tardif commençant avant la limite ; on recule tant que la sortie
        // reprend trop tard (pertes après `reset` plus longues que prévu).
        let mut previous = usize::MAX;
        for _ in 0..8 {
            let object = objects.partition_point(|&start| start <= limit);
            if object <= 1 || object >= previous {
                break;
            }
            previous = object;
            if self.resume_at(object - 1, raw_target)? {
                return Ok(target);
            }
            let start = objects[object - 1];
            limit = start.saturating_sub(margin.max(self.decoder.frame_len()) * 2);
        }
        self.restart(raw_target)?;
        Ok(target)
    }
}
