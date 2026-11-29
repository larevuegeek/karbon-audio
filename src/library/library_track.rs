//! Fiche d'une piste pour une bibliothèque : les colonnes habituelles d'un cache de
//! bibliothèque (titre, artiste, album, numéros, durée, débit, forme du signal, format,
//! type MIME, taille), les autres champs à part, la pochette repérée sans être chargée.

use crate::decoder::{SampleFormat, TrackArea, TrackId, list_audio_tracks};
use crate::metadata::{AudioMetadata, read_metadata, read_track_metadata};
use crate::source::format::{AudioFileFormat, expect_audio_format};
use crate::source::codec::AudioCodec;
use crate::source::{format_label, mime_type};
use crate::tags::{Picture, ReplayGain, TagKey, Tags, load_picture};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Séparateur des valeurs multiples dans les colonnes texte (`Artiste A; Artiste B`) ;
/// toutes les valeurs restent dans [`LibraryTrack::tags`].
pub const VALUE_SEPARATOR: &str = "; ";

/// Champs repris dans les colonnes, donc absents de `extra_tags`.
const COLUMN_KEYS: &[TagKey] = &[
    TagKey::Title,
    TagKey::Artist,
    TagKey::Album,
    TagKey::AlbumArtist,
    TagKey::Date,
    TagKey::Genre,
    TagKey::TrackNumber,
    TagKey::TrackTotal,
    TagKey::DiscNumber,
    TagKey::DiscTotal,
];

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LibraryTrack {
    pub path: PathBuf,
    /// `TrackId::WHOLE` pour un fichier ordinaire, piste de la zone pour une image SACD
    /// (à repasser à `open_audio_track` ; s'écrit `stereo/3`).
    pub track: TrackId,

    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    /// Année tirée de la date (`1997` pour `1997-05-12`).
    pub year: Option<i32>,
    /// Date telle qu'écrite dans le tag.
    pub date: Option<String>,
    pub genre: Option<String>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,

    pub duration_seconds: Option<f64>,
    /// Débit moyen en bits par seconde ; `None` pour une piste de SACD.
    pub bitrate: Option<u32>,
    /// Profondeur des formats entiers ; `None` pour les codecs avec perte et le DSD.
    pub bits_per_sample: Option<u8>,
    /// Fréquence ; pour le DSD, fréquence en bits (2 822 400 en DSD64).
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: SampleFormat,

    pub format: AudioFileFormat,
    pub codec: AudioCodec,
    /// Libellé court (`FLAC`, `MP3`, `ALAC`, `DSF`, `SACD`).
    pub audio_format: String,
    pub mime_type: String,

    /// Taille du fichier (de l'image entière pour une piste de SACD).
    pub file_size: u64,
    /// Date de modification, à comparer au prochain passage (`skip_unchanged`).
    pub modified: Option<SystemTime>,

    pub replay_gain: ReplayGain,
    /// Pochette (avant, à défaut la première) ; son contenu se lit avec [`Self::load_cover`].
    pub cover: Option<Picture>,
    /// Champs hors colonnes, par nom (`COMPOSER`, `MUSICBRAINZ_ALBUMID`, noms natifs).
    pub extra_tags: BTreeMap<String, Vec<String>>,
    /// Tags complets, valeurs multiples comprises (images exclues).
    pub tags: Tags,
}

impl LibraryTrack {
    /// Fiche construite à partir des métadonnées lues.
    pub fn from_metadata(path: impl Into<PathBuf>, track: TrackId, metadata: AudioMetadata, modified: Option<SystemTime>) -> Self {
        let AudioMetadata { mut tags, properties } = metadata;
        let text = |key: &TagKey| {
            let values = tags.get_all(key);
            (!values.is_empty()).then(|| values.join(VALUE_SEPARATOR))
        };
        let extra_tags = tags
            .items()
            .iter()
            .filter(|item| !COLUMN_KEYS.contains(&item.key))
            .map(|item| (item.key.name().to_owned(), item.values.clone()))
            .collect();
        let cover = tags.front_cover().cloned();
        let record = Self {
            path: path.into(),
            track,
            title: text(&TagKey::Title),
            artist: text(&TagKey::Artist),
            album: text(&TagKey::Album),
            album_artist: text(&TagKey::AlbumArtist),
            year: tags.year(),
            date: tags.get(&TagKey::Date).map(str::to_owned),
            genre: text(&TagKey::Genre),
            track_number: tags.track_number(),
            track_total: tags.track_total(),
            disc_number: tags.disc_number(),
            disc_total: tags.disc_total(),
            duration_seconds: properties.duration().map(|duration| duration.as_secs_f64()),
            bitrate: properties.bitrate(),
            bits_per_sample: properties.bits_per_sample(),
            sample_rate: properties.sample_rate,
            channels: properties.channels,
            sample_format: properties.sample_format,
            format: properties.format,
            codec: properties.codec,
            audio_format: format_label(properties.format, properties.codec).to_owned(),
            mime_type: mime_type(properties.format, properties.codec).to_owned(),
            file_size: properties.file_size,
            modified,
            replay_gain: tags.replay_gain(),
            cover,
            extra_tags,
            tags: Tags::default(),
        };
        tags.pictures.clear();
        Self { tags, ..record }
    }

    /// Contenu de la pochette, lu dans le fichier ; `None` sans pochette.
    pub fn load_cover(&self) -> io::Result<Option<Vec<u8>>> {
        let Some(picture) = &self.cover else { return Ok(None) };
        load_picture(&mut File::open(&self.path)?, picture).map(Some)
    }
}

/// Pistes à retenir dans une image SACD.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SacdAreas {
    /// Zone stéréo, la multicanal seulement si le disque n'a pas de stéréo.
    #[default]
    PreferStereo,
    /// Les deux zones : chaque morceau apparaît deux fois.
    Both,
}

/// Fiches d'un fichier : une pour un fichier ordinaire, une par piste pour une image SACD.
pub fn scan_file(path: impl AsRef<Path>) -> io::Result<Vec<LibraryTrack>> {
    scan_file_with(path.as_ref(), SacdAreas::default())
}

pub(super) fn scan_file_with(path: &Path, areas: SacdAreas) -> io::Result<Vec<LibraryTrack>> {
    let modified = std::fs::metadata(path)?.modified().ok();
    if expect_audio_format(&path.to_string_lossy()) != AudioFileFormat::SacdIso {
        return Ok(vec![LibraryTrack::from_metadata(path, TrackId::WHOLE, read_metadata(path)?, modified)]);
    }
    let tracks = list_audio_tracks(path)?;
    let has_stereo = tracks.iter().any(|track| track.id.area == TrackArea::Stereo);
    tracks
        .into_iter()
        .filter(|track| areas == SacdAreas::Both || !has_stereo || track.id.area == TrackArea::Stereo)
        .map(|track| Ok(LibraryTrack::from_metadata(path, track.id, read_track_metadata(path, track.id)?, modified)))
        .collect()
}
