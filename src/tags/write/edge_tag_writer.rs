//! Tags d'extrémités (MP3, AAC brut, DTS, AC-3 ; APE, WavPack, TTA, Musepack) :
//!
//! ```text
//! [ID3v2…][audio][APEv2][Lyrics3v2][ID3v1]
//! ```
//!
//! Le tag principal est toujours écrit : ID3v2 en tête, ou APEv2 en fin pour la famille
//! APE. Les autres sont mis à jour s'ils existent, jamais créés. Plusieurs ID3v2 successifs
//! sont fondus en un seul. Lyrics3v2 est recopié tel quel.
//!
//! APEv2 d'un MP3 : chaque bloc garde ses champs (voir `split_for_ape`) ; abîmé, il est
//! recopié tel quel. Abîmé dans la famille APE, l'écriture est refusée.
//!
//! Sur place : le nouvel ID3v2 tient dans l'espace des anciens (remplissage compris). Les
//! tags de fin (APEv2, Lyrics3v2, ID3v1) sont alors réécrits à leur place, le fichier
//! s'allongeant ou raccourcissant si leur taille change : l'audio, avant eux, n'est jamais
//! touché. Sinon (ID3v2 trop grand ou absent) : réécriture complète.

use super::file_rewrite::{copy_range, patch_in_place, patch_with_tail, read_range, rewrite_atomically};
use super::{WriteOptions, WriteOutcome};
use crate::tags::ape::{APE_FOOTER_LEN, ApeFooter, apev2_tag, field_values, parse_ape_items, secondary_apev2_tag};
use crate::tags::id3::{ID3V1_HEAD, ID3V1_LEN, Id3v2Header, id3v1_tag, id3v2_frames, id3v2_tag, is_id3v1};
use crate::tags::tag_model::{PictureData, Tags};
use crate::tags::{CachedSource, EdgeBlocks, load_picture, read_edge_blocks};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// Disposition des tags d'extrémités d'un fichier.
struct EdgeLayout {
    /// Tags ID3v2 successifs en tête, complets.
    leading: Vec<Vec<u8>>,
    audio_start: u64,
    audio_end: u64,
    ape: Option<Vec<u8>>,
    lyrics: Option<Vec<u8>>,
    id3v1: bool,
    len: u64,
}

fn read_layout(file: &mut File) -> io::Result<EdgeLayout> {
    let len = file.metadata()?.len();
    let mut leading = Vec::new();
    let mut position = 0u64;
    while position + 10 <= len {
        let head = read_range(file, position, 10)?;
        let Some(header) = Id3v2Header::parse(&head) else { break };
        let footer = if header.flags & 0x10 != 0 { 10 } else { 0 };
        let total = 10 + header.size as u64 + footer;
        if position + total > len {
            break;
        }
        leading.push(read_range(file, position, total)?);
        position += total;
    }
    let audio_start = position;
    let mut end = len;
    let id3v1 = end >= audio_start + ID3V1_LEN as u64 && is_id3v1(&read_range(file, end - ID3V1_LEN as u64, ID3V1_HEAD as u64)?);
    if id3v1 {
        end -= ID3V1_LEN as u64;
    }
    let mut lyrics = None;
    if end >= audio_start + 15 {
        let trailer = read_range(file, end - 15, 15)?;
        if &trailer[6..] == b"LYRICS200" {
            let size: Option<u64> = std::str::from_utf8(&trailer[..6]).ok().and_then(|text| text.parse().ok());
            if let Some(size) = size.filter(|&size| audio_start + size + 15 <= end) {
                lyrics = Some(read_range(file, end - size - 15, size + 15)?);
                end -= size + 15;
            }
        }
    }
    let mut ape = None;
    if end >= audio_start + APE_FOOTER_LEN as u64 {
        let footer_bytes = read_range(file, end - APE_FOOTER_LEN as u64, APE_FOOTER_LEN as u64)?;
        if let Some(footer) = ApeFooter::parse(&footer_bytes).filter(|footer| audio_start + footer.total_len() <= end) {
            ape = Some(read_range(file, end - footer.total_len(), footer.total_len())?);
            end -= footer.total_len();
        }
    }
    Ok(EdgeLayout { leading, audio_start, audio_end: end, ape, lyrics, id3v1, len })
}

/// `ape_first` : APEv2 est le tag principal (famille APE).
pub(crate) fn write_edge_tags(path: &Path, tags: &Tags, options: &WriteOptions, ape_first: bool) -> io::Result<WriteOutcome> {
    let layout = read_layout(&mut File::open(path)?)?;
    let version = options.id3v2_version.resolve(layout.leading.first().map(Vec::as_slice));
    let mut tail = Vec::new();
    let mut id3v2_tags = None;
    match &layout.ape {
        Some(old) if !ape_first => {
            let (primary, ape) = split_for_ape(path, tags, old)?;
            id3v2_tags = Some(primary);
            tail.extend(ape);
        }
        Some(old) if parse_ape_items(old).is_none() => {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Tag APE abîmé : laissé tel quel, tags non écrits"));
        }
        _ if ape_first => tail.extend(apev2_tag(tags, layout.ape.as_deref())),
        _ => {}
    }
    let id3v2_tags = id3v2_tags.as_ref().unwrap_or(tags);
    let frames = (!ape_first || !layout.leading.is_empty()).then(|| id3v2_frames(id3v2_tags, &layout.leading, version));
    if let Some(lyrics) = &layout.lyrics {
        tail.extend_from_slice(lyrics);
    }
    if layout.id3v1 {
        tail.extend_from_slice(&id3v1_tag(tags));
    }

    let leading_len = layout.audio_start as usize;
    let id3_fits = frames.as_ref().is_none_or(|frames| leading_len >= 10 + frames.len());
    let tail_fits = tail.len() as u64 == layout.len - layout.audio_end;
    if id3_fits && !options.force_rewrite {
        let mut patches = Vec::new();
        if let Some(frames) = &frames {
            patches.push((0, id3v2_tag(frames, version, leading_len - 10)));
        }
        if tail_fits {
            if !tail.is_empty() {
                patches.push((layout.audio_end, tail));
            }
            patch_in_place(path, &patches)?;
        } else {
            patch_with_tail(path, &patches, layout.audio_end, &tail)?;
        }
        return Ok(WriteOutcome::InPlace);
    }
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        if let Some(frames) = &frames {
            output.write_all(&id3v2_tag(frames, version, frames.len() + options.padding))?;
        }
        copy_range(original, layout.audio_start, layout.audio_end - layout.audio_start, output)?;
        output.write_all(&tail)
    })?;
    Ok(WriteOutcome::Rewritten)
}

/// MP3 avec un APEv2 : chaque bloc garde ses champs. Renvoie les tags de l'ID3v2 (sans
/// les champs propres à l'APE restés inchangés) et le nouveau bloc APE.
fn split_for_ape(path: &Path, tags: &Tags, old_ape: &[u8]) -> io::Result<(Tags, Vec<u8>)> {
    let mut source = CachedSource::new(File::open(path)?)?;
    let EdgeBlocks { id3v2, ape, id3v1 } = read_edge_blocks(&mut source)?;
    let (id3v2, ape) = (id3v2.unwrap_or_default(), ape.unwrap_or_default());
    // Tags lus, fusionnés comme à la lecture.
    let mut before = id3v2.clone();
    before.merge_missing(ape.clone());
    if let Some(id3v1) = id3v1 {
        before.merge_missing(id3v1);
    }
    before.remove_popm();
    let pictures_changed = !same_pictures(&mut source, &before, tags)?;
    let mut primary = tags.clone();
    for item in ape.items() {
        let key = &item.key;
        if field_values(&id3v2, key).is_empty() && field_values(tags, key) == field_values(&before, key) {
            primary.remove(key);
        }
    }
    if id3v2.pictures.is_empty() && !pictures_changed {
        primary.pictures.clear();
    }
    let ape = secondary_apev2_tag(old_ape, tags, &before, pictures_changed);
    Ok((primary, ape))
}

/// Mêmes images, dans le même ordre ; `after` a ses images chargées.
fn same_pictures(source: &mut CachedSource<File>, before: &Tags, after: &Tags) -> io::Result<bool> {
    if before.pictures.len() != after.pictures.len() {
        return Ok(false);
    }
    for (old, new) in before.pictures.iter().zip(&after.pictures) {
        if (old.kind, &old.description) != (new.kind, &new.description) {
            return Ok(false);
        }
        let PictureData::Loaded(new_data) = &new.data else { return Ok(false) };
        if load_picture(source, old)? != *new_data {
            return Ok(false);
        }
    }
    Ok(true)
}
