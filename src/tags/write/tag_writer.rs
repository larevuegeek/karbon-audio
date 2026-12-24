//! Écriture des tags : les `Tags` passés sont l'état voulu (lire, modifier, écrire). Un
//! champ compris absent est supprimé ; ce que le modèle ne représente pas (notes `POPM`,
//! `PRIV`, chapitres, atomes binaires, blocs inconnus…) est recopié depuis l'original.
//!
//! Les images `Deferred` désignent des positions dans le fichier écrit : elles y sont
//! relues avant toute modification. Une image venue d'un autre fichier doit être `Loaded`.
//!
//! Le nouveau tag remplace l'ancien sur place quand il tient dans son espace, remplissage
//! compris ; sinon le fichier est réécrit de façon atomique avec `padding` octets de
//! remplissage, pour que les modifications suivantes se fassent sur place.

use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use crate::tags::tag_model::{PictureData, Tags, resolved_mime};
use crate::tags::chunks::Flavor;
use crate::tags::{CachedSource, load_picture};
use std::fs::File;
use std::io;
use std::path::Path;

/// Version d'ID3v2 écrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Id3v2Version {
    /// ID3v2.3 : textes en ISO-8859-1 ou UTF-16, lu par tous les logiciels.
    V23,
    /// ID3v2.4 : textes en UTF-8, valeurs multiples normalisées.
    #[default]
    V24,
    /// Version du tag existant (une 2.2 passe en 2.3) ; 2.3 pour un fichier qui n'en a pas.
    Original,
}

impl Id3v2Version {
    /// Version à écrire, d'après l'ancien tag (`ID3…`) pour `Original`.
    pub(crate) fn resolve(self, old: Option<&[u8]>) -> Self {
        match self {
            Self::Original if old.is_some_and(|old| old.starts_with(b"ID3") && old.get(3) == Some(&4)) => Self::V24,
            Self::Original => Self::V23,
            version => version,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOptions {
    pub id3v2_version: Id3v2Version,
    /// Remplissage laissé après le tag lors d'une réécriture.
    pub padding: usize,
    /// Réécrit le fichier même si le tag tiendrait sur place (essais).
    #[doc(hidden)]
    pub force_rewrite: bool,
    /// Fichier en lecture seule (bibliothèque restaurée d'une sauvegarde, copiée d'un CD) :
    /// écrit quand même, l'attribut levé le temps de l'écriture puis remis. Faux : refusé
    /// (`PermissionDenied`).
    pub write_read_only: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self { id3v2_version: Id3v2Version::V24, padding: 4096, force_rewrite: false, write_read_only: false }
    }
}

/// Manière dont le fichier a été modifié.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// Seules les zones des tags ont été écrites (tags de fin compris : le fichier peut alors
    /// changer de longueur, l'audio restant intact).
    InPlace,
    /// Le fichier a été réécrit (copie de l'audio, puis renommage).
    Rewritten,
}

pub fn write_tags(path: impl AsRef<Path>, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let path = path.as_ref();
    let lifted = if options.write_read_only { super::file_rewrite::lift_read_only(path)? } else { None };
    let result = write_writable(path, tags, options);
    if let Some(permissions) = lifted {
        // Au mieux : l'écriture faite reste valable même si l'attribut ne revient pas
        let _ = std::fs::set_permissions(path, permissions);
    }
    result
}

fn write_writable(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let (format, tags) = {
        let mut source = CachedSource::new(File::open(path)?)?;
        let format = match read_audio_analysis_from(&mut source)?.format {
            AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
            _ => AudioFileFormat::Unknown,
        };
        (format, with_loaded_pictures(&mut source, tags)?)
    };
    match format {
        AudioFileFormat::MpegAudio | AudioFileFormat::RawAac | AudioFileFormat::Dts | AudioFileFormat::Ac3 | AudioFileFormat::Eac3 => {
            super::edge_tag_writer::write_edge_tags(path, &tags, options, false)
        }
        AudioFileFormat::Ape | AudioFileFormat::WavPack | AudioFileFormat::Tta | AudioFileFormat::Musepack => {
            super::edge_tag_writer::write_edge_tags(path, &tags, options, true)
        }
        AudioFileFormat::Flac => crate::tags::vorbis::write_flac_tags(path, &tags, options),
        AudioFileFormat::Ogg => crate::tags::vorbis::write_ogg_tags(path, &tags, options),
        AudioFileFormat::Wave => crate::tags::chunks::write_chunk_tags(path, Flavor::Riff, &tags, options),
        AudioFileFormat::Aiff => crate::tags::chunks::write_chunk_tags(path, Flavor::Aiff, &tags, options),
        AudioFileFormat::Dff => crate::tags::chunks::write_chunk_tags(path, Flavor::Dff, &tags, options),
        AudioFileFormat::Caf => crate::tags::chunks::write_chunk_tags(path, Flavor::Caf, &tags, options),
        AudioFileFormat::Dsf => crate::tags::chunks::write_dsf_tags(path, &tags, options),
        AudioFileFormat::Asf => crate::tags::asf::write_asf_tags(path, &tags, options),
        AudioFileFormat::Matroska => crate::tags::matroska::write_matroska_tags(path, &tags, options),
        AudioFileFormat::Mpeg4 => crate::tags::mp4::write_mp4_tags(path, &tags, options),
        AudioFileFormat::SacdIso => Err(io::Error::new(io::ErrorKind::Unsupported, "Image SACD : tags en lecture seule")),
        AudioFileFormat::Unknown => Err(io::Error::new(io::ErrorKind::Unsupported, "Format audio non reconnu")),
        _ => Err(io::Error::new(io::ErrorKind::Unsupported, "Écriture des tags pas encore prise en charge pour ce format")),
    }
}

/// Copie des tags dont les images sont chargées depuis le fichier, sans les notes `POPM`.
fn with_loaded_pictures(source: &mut CachedSource<File>, tags: &Tags) -> io::Result<Tags> {
    let mut tags = tags.clone();
    tags.remove_popm();
    let len = source.len();
    for picture in &mut tags.pictures {
        if let PictureData::Deferred { offset, len: picture_len } = picture.data {
            if offset.checked_add(picture_len).is_none_or(|end| end > len) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "Image hors du fichier écrit : la charger (`Loaded`) avant l'écriture"));
            }
            picture.data = PictureData::Loaded(load_picture(source, picture)?);
        }
        // Jamais de type incomplet (« image/ ») ni « image/jpg » écrit.
        picture.mime = resolved_mime(&picture.mime, picture_bytes(&picture.data));
    }
    Ok(tags)
}

/// Octets d'une image chargée.
pub(crate) fn picture_bytes(data: &PictureData) -> &[u8] {
    match data {
        PictureData::Loaded(bytes) => bytes,
        PictureData::Deferred { .. } => &[],
    }
}
