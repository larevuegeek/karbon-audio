//! Décodeur d'un fichier Matroska / WebM : trames du lecteur de conteneur, décodées par le
//! codec de la piste.
//!
//! Positions en échantillons « bruts » (toutes les trames décodées), comptées au décodage :
//! les horodatages Matroska (à la milliseconde par défaut) ne servent qu'à se recaler après
//! un déplacement. En mode sans blanc, l'amorce `CodecDelay` est retirée en tête et le
//! `DiscardPadding` de la dernière trame en fin de flux.

use super::matroska_packet_decoder::open_packet_decoder;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, PacketDecoder, ReadSeek, SampleFormat, unsupported};
use crate::source::format::matroska::{MatroskaCodec, MatroskaReader};
use std::io;

const NANOSECONDS: u128 = 1_000_000_000;

pub struct MatroskaDecoder {
    reader: MatroskaReader,
    decoder: Box<dyn PacketDecoder>,
    spec: AudioSpec,
    gapless: bool,
    /// Échantillons bruts d'amorce, retirés en mode sans blanc.
    start: u64,
    preroll: u64,
    total: Option<u64>,
    /// Échantillon brut de la prochaine trame décodée.
    raw_position: u64,
    /// Après un déplacement : position à reprendre de l'horodatage du prochain bloc.
    resync: bool,
    /// Rien n'est rendu avant cet échantillon brut.
    skip_until: u64,
    trimmed_int: Vec<Vec<i32>>,
    trimmed_float: Vec<Vec<f32>>,
    decode_errors: u64,
}

impl MatroskaDecoder {
    pub fn from_source(source: Box<dyn ReadSeek>, options: DecoderOptions) -> io::Result<Self> {
        let mut reader = MatroskaReader::open(source)?;
        let (decoder, preroll) = open_packet_decoder(&mut reader, options)?;
        let spec = decoder.spec();
        let rate = u128::from(spec.sample_rate);
        let track = reader.track();
        // Amorce : `CodecDelay` (en nanosecondes, arrondi à l'échantillon le plus proche), à
        // défaut le pré-saut de l'en-tête Opus. Vorbis : l'amorce est la sortie du premier
        // paquet, déjà écartée par le décodeur ; FFmpeg l'annonce aussi en `CodecDelay`.
        let mut delay = nanoseconds_to_samples(track.codec_delay, rate);
        match &track.codec {
            MatroskaCodec::Opus { head } if track.codec_delay == 0 && head.len() >= 12 => {
                delay = u64::from(u16::from_le_bytes([head[10], head[11]]));
            }
            MatroskaCodec::Vorbis { .. } => delay = 0,
            _ => {}
        }
        let preroll = preroll.max(nanoseconds_to_samples(track.seek_pre_roll, rate));
        let start = if options.gapless { delay } else { 0 };
        let segment = reader.segment();
        // Durée annoncée par le segment, amorce comprise et arrondie à l'unité d'horodatage :
        // une estimation, la durée exacte n'est connue qu'en fin de décodage.
        let total = segment.duration.map(|duration| {
            let nanoseconds = duration * segment.timestamp_scale as f64;
            ((nanoseconds * spec.sample_rate as f64 / 1e9).round() as u64).saturating_sub(start)
        });
        let channels = usize::from(spec.channels);
        Ok(Self {
            reader,
            decoder,
            spec,
            gapless: options.gapless,
            start,
            preroll,
            total,
            raw_position: 0,
            resync: false,
            skip_until: start,
            trimmed_int: vec![Vec::new(); channels],
            trimmed_float: vec![Vec::new(); channels],
            decode_errors: 0,
        })
    }

    /// Trames ignorées car indécodables.
    #[cfg(test)]
    pub(crate) fn decode_errors(&self) -> u64 {
        self.decode_errors
    }
}

/// Durée en nanosecondes convertie en échantillons, à l'arrondi le plus proche.
fn nanoseconds_to_samples(nanoseconds: u64, rate: u128) -> u64 {
    ((u128::from(nanoseconds) * rate + NANOSECONDS / 2) / NANOSECONDS) as u64
}

fn copy_planes<T: Copy>(source: &[Vec<T>], target: &mut [Vec<T>], from: usize, to: usize) {
    for (target, source) in target.iter_mut().zip(source) {
        target.clear();
        target.extend_from_slice(&source[from..to]);
    }
}

impl AudioDecoder for MatroskaDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.total
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let scale = i128::from(self.reader_scale());
        let Some(packet) = self.reader.next_packet()? else {
            return Ok(None);
        };
        let rate = u128::from(self.spec.sample_rate);
        if self.resync {
            if let Some(time) = packet.time {
                let nanoseconds = (i128::from(time) * scale).max(0) as u128;
                self.raw_position = (nanoseconds * rate / NANOSECONDS) as u64;
                self.resync = false;
            }
        }
        let discard = match self.gapless {
            true => nanoseconds_to_samples(u64::try_from(packet.discard_padding).unwrap_or(0), rate),
            false => 0,
        };
        let block = match self.decoder.decode(packet.data) {
            Ok(block) => block,
            Err(_) => {
                // Trame corrompue : ignorée, comme le font libFLAC et FFmpeg.
                self.decode_errors += 1;
                let planes = match self.spec.format {
                    SampleFormat::Float => AudioPlanes::Float(&self.trimmed_float),
                    _ => AudioPlanes::Int(&self.trimmed_int),
                };
                return Ok(Some(AudioBlock { spec: self.spec, frames: 0, planes }));
            }
        };
        let frames = block.frames as u64;
        let first = self.raw_position;
        self.raw_position += frames;
        let from = self.skip_until.saturating_sub(first).min(frames) as usize;
        let to = (frames - discard.min(frames)) as usize;
        let to = to.max(from);
        if from == 0 && to == block.frames {
            return Ok(Some(block));
        }
        let planes = match block.planes {
            AudioPlanes::Int(planes) => {
                copy_planes(planes, &mut self.trimmed_int, from, to);
                AudioPlanes::Int(&self.trimmed_int)
            }
            AudioPlanes::Float(planes) => {
                copy_planes(planes, &mut self.trimmed_float, from, to);
                AudioPlanes::Float(&self.trimmed_float)
            }
            AudioPlanes::Dsd(_) => return Err(unsupported("DSD dans Matroska")),
        };
        Ok(Some(AudioBlock { spec: block.spec, frames: to - from, planes }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = self.total.map_or(frame, |total| frame.min(total));
        let raw = target.saturating_add(self.start);
        let rate = u128::from(self.spec.sample_rate.max(1));
        let from = raw.saturating_sub(self.preroll);
        let ticks = (u128::from(from) * NANOSECONDS / rate / u128::from(self.reader_scale().max(1))) as i64;
        self.reader.seek_to_time(ticks)?;
        if from == 0 {
            self.decoder.restart();
        } else {
            self.decoder.reset();
        }
        self.raw_position = 0;
        self.resync = true;
        self.skip_until = raw;
        Ok(target)
    }

    fn select_stereo(&mut self) -> bool {
        let selected = self.decoder.select_stereo();
        self.spec = self.decoder.spec();
        let channels = usize::from(self.spec.channels);
        self.trimmed_int.resize_with(channels, Vec::new);
        self.trimmed_float.resize_with(channels, Vec::new);
        selected
    }
}

impl MatroskaDecoder {
    fn reader_scale(&self) -> u64 {
        self.reader.segment().timestamp_scale
    }
}

#[cfg(test)]
#[path = "matroska_decoder_tests.rs"]
mod tests;
