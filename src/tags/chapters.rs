//! Chapitres d'un fichier (podcasts, livres audio) : frames `CHAP` et `CTOC` d'ID3v2, liste
//! Nero `chpl` d'un MP4, champs `CHAPTER001`, `CHAPTER001NAME` et `CHAPTER001URL` d'un
//! commentaire Vorbis (Ogg, Opus, FLAC). Les chapitres QuickTime en piste texte ne sont pas lus.

use super::cached_source::CachedSource;
use super::id3::read_id3v2_chapters;
use super::mp4::read_mp4_chapters;
use super::tag_model::{TagKey, Tags};
use super::vorbis::{read_flac_tags, read_ogg_tags};
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

#[cfg(test)]
#[path = "chapters_tests.rs"]
mod tests;

/// Un chapitre ; positions en secondes depuis le début du fichier.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Chapter {
    pub start_seconds: f64,
    /// Fin annoncée (ID3), sinon début du chapitre suivant ; `None` pour le dernier.
    pub end_seconds: Option<f64>,
    pub title: Option<String>,
    pub url: Option<String>,
}

pub fn read_chapters(path: impl AsRef<Path>) -> io::Result<Vec<Chapter>> {
    read_chapters_from(File::open(path)?)
}

/// Chapitres d'une source quelconque, dans l'ordre de lecture ; liste vide s'il n'y en a pas.
/// Un ID3v2 en tête est lu quel que soit le format (MP3, AAC brut, FLAC précédé d'ID3).
pub fn read_chapters_from(source: impl Read + Seek) -> io::Result<Vec<Chapter>> {
    let mut source = CachedSource::new(source)?;
    let source = &mut source;
    let format = match read_audio_analysis_from(&mut *source).map(|analysis| analysis.format) {
        Ok(AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format)) => format,
        _ => AudioFileFormat::Unknown,
    };
    source.seek(SeekFrom::Start(0))?;
    while let Some(chapters) = read_id3v2_chapters(source)? {
        if !chapters.is_empty() {
            return Ok(chapters);
        }
    }
    let start = source.stream_position()?;
    let len = source.len();
    Ok(match format {
        AudioFileFormat::Mpeg4 => read_mp4_chapters(source, start, len)?,
        AudioFileFormat::Flac => vorbis_chapters(&read_flac_tags(source, start)?),
        AudioFileFormat::Ogg => vorbis_chapters(&read_ogg_tags(source, start)?),
        _ => Vec::new(),
    })
}

/// `CHAPTER001=00:01:02.500`, `CHAPTER001NAME=…`, `CHAPTER001URL=…` (spécification de
/// Vorbis), rangés par numéro ; un chapitre sans heure lisible est écarté.
pub(crate) fn vorbis_chapters(tags: &Tags) -> Vec<Chapter> {
    let mut numbered: Vec<(u32, Chapter)> = Vec::new();
    for item in tags.items() {
        let TagKey::Native(name) = &item.key else { continue };
        let Some(rest) = name.get(..7).filter(|head| head.eq_ignore_ascii_case("CHAPTER")).map(|_| &name[7..]) else { continue };
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (Ok(number), field) = (rest[..digits].parse::<u32>(), &rest[digits..]) else { continue };
        let Some(value) = item.values.first().map(|value| value.trim()).filter(|value| !value.is_empty()) else { continue };
        let index = match numbered.iter().position(|(known, _)| *known == number) {
            Some(index) => index,
            None => {
                numbered.push((number, Chapter { start_seconds: f64::NAN, end_seconds: None, title: None, url: None }));
                numbered.len() - 1
            }
        };
        let chapter = &mut numbered[index].1;
        match field.to_ascii_uppercase().as_str() {
            "" => chapter.start_seconds = parse_clock(value).unwrap_or(f64::NAN),
            "NAME" => chapter.title = Some(value.to_string()),
            "URL" => chapter.url = Some(value.to_string()),
            _ => {}
        }
    }
    numbered.retain(|(_, chapter)| chapter.start_seconds.is_finite());
    numbered.sort_by_key(|(number, _)| *number);
    with_following_ends(numbered.into_iter().map(|(_, chapter)| chapter).collect())
}

/// `HH:MM:SS.mmm` (heures et millisecondes facultatives).
fn parse_clock(text: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in text.split(':') {
        let value: f64 = part.trim().parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        total = total * 60.0 + value;
    }
    Some(total)
}

/// Fin de chaque chapitre sans fin annoncée : début du suivant.
pub(crate) fn with_following_ends(mut chapters: Vec<Chapter>) -> Vec<Chapter> {
    for index in 1..chapters.len() {
        if chapters[index - 1].end_seconds.is_none() {
            chapters[index - 1].end_seconds = Some(chapters[index].start_seconds);
        }
    }
    chapters
}
