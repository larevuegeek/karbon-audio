//! Pistes d'un fichier : un fichier ordinaire en contient une, une image SACD une par piste
//! de chacune de ses zones (stéréo, multicanal). Le décodeur d'une piste est borné à
//! celle-ci : sa durée, ses positions et sa fin lui sont propres, et deux pistes voisines
//! s'enchaînent sans blanc.

use super::sacd::SacdDecoder;
use super::{AudioDecoder, DecoderOptions, ReadSeek, SampleFormat, open_audio_decoder_from};
use crate::analyser::read_audio_analysis_from;
use crate::source::format::sacd::{FRAMES_PER_SECOND, SacdArea, read_sacd_disc};
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::fmt;
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;
use std::str::FromStr;

/// Partie du fichier où se trouve la piste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TrackArea {
    /// Fichier entier (fichier ordinaire, une seule piste).
    Whole,
    /// Zone stéréo d'un SACD.
    Stereo,
    /// Zone multicanal d'un SACD.
    Multichannel,
}

/// Identifiant stable d'une piste, à conserver avec le chemin du fichier. Il s'écrit `1`
/// pour un fichier ordinaire, `stereo/3` ou `multichannel/3` pour une piste de SACD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackId {
    pub area: TrackArea,
    /// Numéro de la piste dans sa zone, à partir de 1.
    pub number: u16,
}

impl TrackId {
    /// Piste unique d'un fichier ordinaire.
    pub const WHOLE: Self = Self { area: TrackArea::Whole, number: 1 };
}

impl fmt::Display for TrackId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.area {
            TrackArea::Whole => write!(formatter, "{}", self.number),
            TrackArea::Stereo => write!(formatter, "stereo/{}", self.number),
            TrackArea::Multichannel => write!(formatter, "multichannel/{}", self.number),
        }
    }
}

impl FromStr for TrackId {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Self> {
        let (area, number) = match text.split_once('/') {
            None => (TrackArea::Whole, text),
            Some(("stereo", number)) => (TrackArea::Stereo, number),
            Some(("multichannel", number)) => (TrackArea::Multichannel, number),
            Some(_) => return Err(invalid_track()),
        };
        match number.parse() {
            Ok(number) if number > 0 => Ok(Self { area, number }),
            _ => Err(invalid_track()),
        }
    }
}

/// Description d'une piste, sans la décoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AudioTrack {
    pub id: TrackId,
    pub sample_rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
    /// Durée en échantillons par canal (en bits par canal pour le DSD), si elle est connue.
    pub frames: Option<u64>,
}

fn invalid_track() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Piste inexistante")
}

pub fn list_audio_tracks(path: impl AsRef<Path>) -> io::Result<Vec<AudioTrack>> {
    list_audio_tracks_from(Box::new(File::open(path)?))
}

/// Pistes d'une source : stéréo puis multicanal pour un SACD, une seule sinon.
pub fn list_audio_tracks_from(mut source: Box<dyn ReadSeek>) -> io::Result<Vec<AudioTrack>> {
    if is_sacd(&mut source)? {
        let disc = read_sacd_disc(&mut source)?;
        let mut tracks = Vec::new();
        for (area, kind) in [(&disc.stereo, TrackArea::Stereo), (&disc.multichannel, TrackArea::Multichannel)] {
            let Some(area) = area else { continue };
            for (index, (_, frames)) in sacd_ranges(area).into_iter().enumerate() {
                tracks.push(AudioTrack {
                    id: TrackId { area: kind, number: index as u16 + 1 },
                    sample_rate: area.sample_rate,
                    channels: area.channels,
                    format: SampleFormat::Dsd,
                    frames: Some(frames * sacd_frame_bits(area)),
                });
            }
        }
        return Ok(tracks);
    }
    let decoder = open_audio_decoder_from(source, DecoderOptions::default())?;
    let spec = decoder.spec();
    Ok(vec![AudioTrack {
        id: TrackId::WHOLE,
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        format: spec.format,
        frames: decoder.total_frames(),
    }])
}

pub fn open_audio_track(path: impl AsRef<Path>, id: TrackId, options: DecoderOptions) -> io::Result<Box<dyn AudioDecoder>> {
    open_audio_track_from(Box::new(File::open(path)?), id, options)
}

/// Décodeur borné à la piste `id` ; `TrackId::WHOLE` ouvre le fichier entier (pour un SACD :
/// la zone stéréo, à défaut la multicanal, prégap compris).
pub fn open_audio_track_from(mut source: Box<dyn ReadSeek>, id: TrackId, options: DecoderOptions) -> io::Result<Box<dyn AudioDecoder>> {
    if id.area == TrackArea::Whole {
        return if id.number == 1 { open_audio_decoder_from(source, options) } else { Err(invalid_track()) };
    }
    if !is_sacd(&mut source)? {
        return Err(invalid_track());
    }
    let disc = read_sacd_disc(&mut source)?;
    let area = match id.area {
        TrackArea::Stereo => disc.stereo,
        _ => disc.multichannel,
    }
    .ok_or_else(invalid_track)?;
    let (first, frames) = *sacd_ranges(&area).get(usize::from(id.number) - 1).ok_or_else(invalid_track)?;
    Ok(Box::new(SacdDecoder::with_range(source, area, first, frames)?))
}

fn is_sacd(source: &mut Box<dyn ReadSeek>) -> io::Result<bool> {
    let analysis = read_audio_analysis_from(&mut *source)?;
    source.seek(SeekFrom::Start(0))?;
    Ok(matches!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::SacdIso) | AudioFormatResult::Candidate(AudioFileFormat::SacdIso)
    ))
}

/// Bits DSD par canal et par trame de 1/75 s.
fn sacd_frame_bits(area: &SacdArea) -> u64 {
    u64::from(area.sample_rate) / FRAMES_PER_SECOND
}

/// Plages des pistes (première trame, durée) ; une zone sans liste de pistes en forme une.
fn sacd_ranges(area: &SacdArea) -> Vec<(u64, u64)> {
    let ranges: Vec<(u64, u64)> = area
        .tracks
        .iter()
        .filter(|track| track.frames > 0 && track.start_frame < area.frames)
        .map(|track| (track.start_frame, track.frames.min(area.frames - track.start_frame)))
        .collect();
    if ranges.is_empty() { vec![(0, area.frames)] } else { ranges }
}
