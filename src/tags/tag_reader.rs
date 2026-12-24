//! Lecture des tags d'un fichier : seules les zones de métadonnées sont lues, les images
//! restent dans le fichier (`load_picture` les lit à la demande).
//!
//! Tags d'extrémités (MP3, AAC brut, APE, WavPack, TTA, Musepack, DTS, AC-3) : ID3v2 en
//! tête, puis en fin de fichier ID3v1, Lyrics3v2 (sauté), APEv2 et ID3v2 à pied. Les
//! champs absents du tag principal sont complétés par les autres.

use super::ape::{APE_FOOTER_LEN, ApeFooter, read_apev2};
use super::asf::read_asf_tags;
use super::cached_source::CachedSource;
use super::chunks::{read_aiff_tags, read_caf_tags, read_dff_tags, read_dsf_tags, read_wave_tags};
use super::id3::{ID3V1_LEN, parse_id3v1, read_id3v2, synchsafe};
use super::matroska::read_matroska_tags;
use super::mp4::read_mp4_tags;
use super::sacd::read_sacd_tags;
use super::tag_model::{Picture, PictureData, Tags, clean_mime, resolved_mime};
use super::vorbis::{read_flac_tags, read_ogg_tags};
use crate::analyser::read_audio_analysis_from;
use crate::decoder::{TrackArea, TrackId};
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub fn read_tags(path: impl AsRef<Path>) -> io::Result<Tags> {
    read_tags_from(File::open(path)?)
}

/// Tags d'une source quelconque (fichier, partage réseau, mémoire), lue par fenêtres.
pub fn read_tags_from(source: impl Read + Seek) -> io::Result<Tags> {
    let mut source = CachedSource::new(source)?;
    let mut tags = read_format_tags(&mut source)?;
    resolve_mimes(&mut source, &mut tags);
    Ok(tags)
}

/// Types MIME des images rangés, devinés d'après leurs premiers octets s'ils manquent.
fn resolve_mimes(source: &mut (impl Read + Seek), tags: &mut Tags) {
    for picture in &mut tags.pictures {
        let mime = clean_mime(&picture.mime);
        picture.mime = if mime.is_empty() {
            let head = match &picture.data {
                PictureData::Loaded(bytes) => bytes.get(..16).unwrap_or(bytes).to_vec(),
                PictureData::Deferred { offset, len } => {
                    let mut head = vec![0u8; (*len).min(16) as usize];
                    // Au mieux : une image hors du fichier garde un type vide.
                    let read = source.seek(SeekFrom::Start(*offset)).and_then(|_| source.read_exact(&mut head));
                    if read.is_err() {
                        head.clear();
                    }
                    head
                }
            };
            resolved_mime("", &head)
        } else {
            mime
        };
    }
}

fn read_format_tags<R: Read + Seek>(source: &mut CachedSource<R>) -> io::Result<Tags> {
    // Un fichier abîmé ou mal nommé garde ses tags d'extrémités.
    let format = match read_audio_analysis_from(&mut *source).map(|analysis| analysis.format) {
        Ok(AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format)) => format,
        _ => AudioFileFormat::Unknown,
    };
    source.seek(SeekFrom::Start(0))?;
    let len = source.len();
    if let AudioFileFormat::Ape | AudioFileFormat::WavPack | AudioFileFormat::Tta | AudioFileFormat::Musepack = format {
        return read_edge_tags(source, true);
    }
    // ID3v2 placé devant le conteneur (FLAC, WAV…) : il complète les tags du format.
    let prefix = read_leading_id3v2(source)?;
    let start = source.stream_position()?;
    let tags = match format {
        AudioFileFormat::Flac => read_flac_tags(source, start)?,
        AudioFileFormat::Ogg => read_ogg_tags(source, start)?,
        AudioFileFormat::Mpeg4 => read_mp4_tags(source, start, len)?,
        AudioFileFormat::Asf => read_asf_tags(source, start, len)?,
        AudioFileFormat::Wave => read_wave_tags(source, start, len)?,
        AudioFileFormat::Aiff => read_aiff_tags(source, start, len)?,
        AudioFileFormat::Dsf => read_dsf_tags(source, start, len)?,
        AudioFileFormat::Dff => read_dff_tags(source, start, len)?,
        AudioFileFormat::Caf => read_caf_tags(source, start, len)?,
        AudioFileFormat::Matroska => read_matroska_tags(source, start, len)?,
        AudioFileFormat::SacdIso => read_sacd_tags(source, None)?,
        _ => return read_edge_tags(source, false),
    };
    Ok(match prefix {
        Some(prefix) if tags.is_empty() => prefix,
        Some(prefix) => {
            let mut tags = tags;
            tags.merge_missing(prefix);
            tags
        }
        None => tags,
    })
}

/// ID3v2 en tête, éventuellement plusieurs à la suite ; la source reste après le dernier.
fn read_leading_id3v2(source: &mut (impl Read + Seek)) -> io::Result<Option<Tags>> {
    let mut id3v2: Option<Tags> = None;
    while let Some(tags) = read_id3v2(source)? {
        match &mut id3v2 {
            Some(first) => first.merge_missing(tags),
            None => id3v2 = Some(tags),
        }
    }
    Ok(id3v2)
}

/// Tags d'une piste désignée comme pour `open_audio_track` : ceux du fichier pour
/// `TrackId::WHOLE`, ceux de l'album complétés par le texte de la piste pour un SACD.
pub fn read_track_tags(path: impl AsRef<Path>, id: TrackId) -> io::Result<Tags> {
    read_track_tags_from(File::open(path)?, id)
}

pub fn read_track_tags_from(source: impl Read + Seek, id: TrackId) -> io::Result<Tags> {
    if id.area == TrackArea::Whole {
        return read_tags_from(source);
    }
    let mut source = CachedSource::new(source)?;
    if !crate::source::format::sacd::has_master_toc(&mut source)? {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Piste {id} absente : le fichier n'est pas une image SACD")));
    }
    let mut tags = read_sacd_tags(&mut source, Some((id.area, id.number)))?;
    resolve_mimes(&mut source, &mut tags);
    Ok(tags)
}

/// Contenu d'une image ; `source` est le fichier dont elle vient.
pub fn load_picture(source: &mut (impl Read + Seek), picture: &Picture) -> io::Result<Vec<u8>> {
    match &picture.data {
        PictureData::Loaded(bytes) => Ok(bytes.clone()),
        PictureData::Deferred { offset, len } => {
            let len = usize::try_from(*len).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Image trop grande"))?;
            let mut bytes = vec![0u8; len];
            source.seek(SeekFrom::Start(*offset))?;
            source.read_exact(&mut bytes)?;
            Ok(bytes)
        }
    }
}

/// Tags d'extrémités ; APEv2 prioritaire sur ID3v2 si `ape_first`.
fn read_edge_tags<R: Read + Seek>(source: &mut CachedSource<R>, ape_first: bool) -> io::Result<Tags> {
    let EdgeBlocks { id3v2, ape, id3v1 } = read_edge_blocks(source)?;
    let order = if ape_first { [ape, id3v2, id3v1] } else { [id3v2, ape, id3v1] };
    let mut tags = Tags::default();
    for found in order.into_iter().flatten() {
        if tags.is_empty() {
            tags = found;
        } else {
            tags.merge_missing(found);
        }
    }
    Ok(tags)
}

/// Tags d'extrémités lus bloc par bloc, sans fusion.
pub(crate) struct EdgeBlocks {
    pub id3v2: Option<Tags>,
    pub ape: Option<Tags>,
    pub id3v1: Option<Tags>,
}

pub(crate) fn read_edge_blocks<R: Read + Seek>(source: &mut CachedSource<R>) -> io::Result<EdgeBlocks> {
    let file_len = source.len();
    // ID3v2 en tête, éventuellement plusieurs à la suite.
    source.seek(SeekFrom::Start(0))?;
    let mut id3v2 = read_leading_id3v2(source)?;

    // Fin du fichier : ID3v1, Lyrics3v2, APEv2, ID3v2 à pied.
    source.prefetch_tail()?;
    let mut end = file_len;
    let mut id3v1 = None;
    if end >= ID3V1_LEN as u64 {
        let mut bytes = [0u8; ID3V1_LEN];
        source.seek(SeekFrom::Start(end - ID3V1_LEN as u64))?;
        source.read_exact(&mut bytes)?;
        if let Some(tags) = parse_id3v1(&bytes) {
            id3v1 = Some(tags);
            end -= ID3V1_LEN as u64;
        }
    }
    if end >= 15 {
        let mut trailer = [0u8; 15];
        source.seek(SeekFrom::Start(end - 15))?;
        source.read_exact(&mut trailer)?;
        if &trailer[6..] == b"LYRICS200" {
            let size: Option<u64> = std::str::from_utf8(&trailer[..6]).ok().and_then(|text| text.parse().ok());
            if let Some(size) = size.filter(|&size| size + 15 <= end) {
                end -= size + 15;
            }
        }
    }
    let mut ape = None;
    if end >= APE_FOOTER_LEN as u64 {
        let mut bytes = [0u8; APE_FOOTER_LEN];
        let footer_position = end - APE_FOOTER_LEN as u64;
        source.seek(SeekFrom::Start(footer_position))?;
        source.read_exact(&mut bytes)?;
        if let Some(footer) = ApeFooter::parse(&bytes).filter(|footer| footer.total_len() <= end) {
            ape = Some(read_apev2(source, footer_position, &footer)?);
            end -= footer.total_len();
        }
    }
    if id3v2.is_none() && end >= 20 {
        // ID3v2.4 placé en fin de fichier, repéré par son pied `3DI`.
        let mut footer = [0u8; 10];
        source.seek(SeekFrom::Start(end - 10))?;
        source.read_exact(&mut footer)?;
        if &footer[..3] == b"3DI" {
            let size = u64::from(synchsafe(&footer[6..10]));
            if let Some(start) = end.checked_sub(size + 20) {
                source.seek(SeekFrom::Start(start))?;
                id3v2 = read_id3v2(source)?;
            }
        }
    }

    Ok(EdgeBlocks { id3v2, ape, id3v1 })
}
