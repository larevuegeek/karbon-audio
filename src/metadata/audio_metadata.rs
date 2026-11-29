//! Métadonnées d'un fichier en une lecture : tags et propriétés audio (format, codec,
//! fréquence, canaux, profondeur, durée, débit moyen). Le fichier n'est ouvert qu'une fois :
//! les tags sont lus, puis le décodeur est ouvert sur la même source sans rien décoder ;
//! ses en-têtes donnent la forme du signal et la durée.

use crate::analyser::read_audio_analysis_from;
use crate::decoder::{DecoderOptions, ReadSeek, SampleFormat, TrackId, open_audio_track_from};
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use crate::tags::{CachedSource, Tags, read_track_tags_from};
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AudioProperties {
    pub format: AudioFileFormat,
    pub codec: AudioCodec,
    /// Fréquence d'échantillonnage ; pour le DSD, fréquence en bits (2 822 400 en DSD64).
    pub sample_rate: u32,
    pub channels: u16,
    /// Forme des échantillons rendus : entiers de `bits` bits (sans perte, PCM), flottants
    /// (codecs avec perte), ou DSD.
    pub sample_format: SampleFormat,
    /// Durée en échantillons par canal ; `None` si ni le conteneur ni la taille ne la donnent.
    pub frames: Option<u64>,
    /// Durée déduite de la taille et du débit (MP3 à débit constant sans en-tête Xing),
    /// donc approchée.
    pub frames_estimated: bool,
    /// Taille du fichier, tags compris.
    pub file_size: u64,
}

impl AudioProperties {
    pub fn duration(&self) -> Option<Duration> {
        let frames = self.frames?;
        (self.sample_rate > 0).then(|| Duration::from_secs_f64(frames as f64 / f64::from(self.sample_rate)))
    }

    /// Profondeur des échantillons entiers (sans perte, PCM) ; `None` pour les codecs avec
    /// perte et le DSD.
    pub fn bits_per_sample(&self) -> Option<u8> {
        match self.sample_format {
            SampleFormat::Int { bits } => Some(bits),
            _ => None,
        }
    }

    /// Débit moyen du fichier en bits par seconde (taille sur durée, tags compris, comme
    /// FFmpeg) ; `None` pour une image SACD, dont la taille couvre toutes les pistes.
    pub fn bitrate(&self) -> Option<u32> {
        if self.format == AudioFileFormat::SacdIso {
            return None;
        }
        let seconds = self.duration()?.as_secs_f64();
        (seconds > 0.0).then(|| (self.file_size as f64 * 8.0 / seconds).round() as u32)
    }
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AudioMetadata {
    pub tags: Tags,
    pub properties: AudioProperties,
}

pub fn read_metadata(path: impl AsRef<Path>) -> io::Result<AudioMetadata> {
    read_track_metadata(path, TrackId::WHOLE)
}

pub fn read_metadata_from(source: Box<dyn ReadSeek>) -> io::Result<AudioMetadata> {
    read_track_metadata_from(source, TrackId::WHOLE)
}

/// Métadonnées d'une piste désignée comme pour `open_audio_track` (piste d'image SACD).
pub fn read_track_metadata(path: impl AsRef<Path>, id: TrackId) -> io::Result<AudioMetadata> {
    read_track_metadata_from(Box::new(File::open(path)?), id)
}

pub fn read_track_metadata_from(source: Box<dyn ReadSeek>, id: TrackId) -> io::Result<AudioMetadata> {
    // Sonde, tags et ouverture du décodeur lisent les mêmes zones : une fenêtre les sert.
    let mut source: Box<dyn ReadSeek> = Box::new(CachedSource::new(source)?);
    let file_size = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let analysis = read_audio_analysis_from(&mut source)?;
    let format = match analysis.format {
        AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
        _ => AudioFileFormat::Unknown,
    };
    source.seek(SeekFrom::Start(0))?;
    let tags = read_track_tags_from(&mut source, id)?;
    source.seek(SeekFrom::Start(0))?;
    let decoder = open_audio_track_from(source, id, DecoderOptions::default())?;
    let spec = decoder.spec();
    let exact = decoder.total_frames();
    let frames = exact.or_else(|| decoder.estimated_total_frames());
    Ok(AudioMetadata {
        tags,
        properties: AudioProperties {
            format,
            codec: analysis.codec,
            sample_rate: spec.sample_rate,
            channels: spec.channels,
            sample_format: spec.format,
            frames,
            frames_estimated: exact.is_none() && frames.is_some(),
            file_size,
        },
    })
}
