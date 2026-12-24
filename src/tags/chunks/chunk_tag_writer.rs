//! Écriture des tags des formats à chunks.
//!
//! - WAV, RF64, BW64 : chunk `id3 ` (toujours écrit, tag complet), `LIST`/`INFO` mis à jour
//!   s'il existe ;
//! - AIFF : chunk `ID3 ` ; `NAME`, `AUTH`, `(c) `, `ANNO` mis à jour s'ils existent ;
//! - DFF : chunk `ID3 ` ; `DIIN` (`DITI` titre, `DIAR` artiste) mis à jour s'il existe ;
//! - DSF : ID3v2 en fin de fichier, désigné par l'en-tête (taille du fichier et pointeur) ;
//! - CAF : chunk `info` (clés d'Apple), avant `data`, suivi d'un chunk `free`.
//!
//! Les chunks de tags gardent leur place ; un chunk de tag nouveau est ajouté en fin de
//! fichier (CAF : avant `data`, qui peut courir jusqu'au bout). Sur place quand chaque chunk
//! réécrit garde sa taille : l'ID3v2 absorbe la différence dans son remplissage, un `JUNK`
//! (WAV) ou `free` (CAF) qui suit un chunk réécrit aussi. Sinon réécriture complète, tailles
//! du conteneur (et `ds64` du RF64) mises à jour ; un `JUNK` suit alors le `LIST`/`INFO`
//! d'un WAV et un `free` l'`info` d'un CAF, pour les modifications suivantes.

use crate::tags::id3::{id3v2_frames, id3v2_tag};
use crate::tags::tag_keys::{caf_info_name, riff_info_id};
use crate::tags::tag_model::{TagKey, Tags};
use crate::tags::write::file_rewrite::{copy_range, patch_in_place, read_range, rewrite_atomically};
use crate::tags::write::{WriteOptions, WriteOutcome};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// `JUNK` laissé après un `LIST`/`INFO` réécrit.
const INFO_PADDING: usize = 256;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Riff,
    Aiff,
    Dff,
    Caf,
}

impl Flavor {
    /// En-tête du conteneur.
    fn container_len(self) -> u64 {
        match self {
            Self::Riff | Self::Aiff => 12,
            Self::Dff => 16,
            Self::Caf => 8,
        }
    }

    fn chunk_header_len(self) -> u64 {
        match self {
            Self::Riff | Self::Aiff => 8,
            Self::Dff | Self::Caf => 12,
        }
    }

    fn aligned(self) -> bool {
        self != Self::Caf
    }

    /// Chunk complet : en-tête, contenu, octet d'alignement.
    fn chunk(self, id: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        match self {
            Self::Riff => out.extend_from_slice(&(content.len() as u32).to_le_bytes()),
            Self::Aiff => out.extend_from_slice(&(content.len() as u32).to_be_bytes()),
            Self::Dff | Self::Caf => out.extend_from_slice(&(content.len() as u64).to_be_bytes()),
        }
        out.extend_from_slice(content);
        if self.aligned() && content.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    /// Chunk de remplissage de `total` octets (en-tête compris), s'il en existe un.
    fn filler(self, total: usize) -> Option<Vec<u8>> {
        let header = self.chunk_header_len() as usize;
        let id = match self {
            Self::Riff => b"JUNK",
            Self::Caf => b"free",
            _ => return None,
        };
        (total >= header && (!self.aligned() || total.is_multiple_of(2))).then(|| self.chunk(id, &vec![0; total - header]))
    }
}

/// Chunk d'origine : identifiant, position, longueur totale (alignement compris), contenu.
struct Chunk {
    id: [u8; 4],
    offset: u64,
    total: u64,
    content: u64,
    content_len: u64,
}

fn read_chunks(file: &mut File, flavor: Flavor, start: u64, len: u64) -> io::Result<Vec<Chunk>> {
    let mut chunks = Vec::new();
    let mut position = start + flavor.container_len();
    let mut ds64_data = None;
    while position + flavor.chunk_header_len() <= len {
        let header = read_range(file, position, flavor.chunk_header_len())?;
        let id: [u8; 4] = header[..4].try_into().unwrap();
        let content = position + flavor.chunk_header_len();
        let mut size = match flavor {
            Flavor::Riff => u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap())),
            Flavor::Aiff => u64::from(u32::from_be_bytes(header[4..8].try_into().unwrap())),
            Flavor::Dff => u64::from_be_bytes(header[4..12].try_into().unwrap()),
            Flavor::Caf => match i64::from_be_bytes(header[4..12].try_into().unwrap()) {
                -1 => len - content,
                size => u64::try_from(size).map_err(|_| invalid("Taille de chunk CAF négative"))?,
            },
        };
        if flavor == Flavor::Riff && &id == b"ds64" && size >= 16 {
            ds64_data = Some(u64::from_le_bytes(read_range(file, content + 8, 8)?.try_into().unwrap()));
        }
        if flavor == Flavor::Riff && &id == b"data" && size == 0xFFFF_FFFF {
            size = ds64_data.unwrap_or(len - content);
        }
        let padded = size + u64::from(flavor.aligned() && size % 2 == 1);
        let total = (flavor.chunk_header_len() + padded).min(len - position);
        chunks.push(Chunk { id, offset: position, total, content, content_len: size.min(len - content) });
        position += total;
    }
    Ok(chunks)
}

/// Contenu du chunk ID3 : ancien tag éventuel, et taille de corps pour tenir sur place.
fn id3_content(tags: &Tags, old: Option<&[u8]>, options: &WriteOptions) -> (Vec<u8>, Option<Vec<u8>>) {
    let olds: Vec<Vec<u8>> = old.filter(|old| old.starts_with(b"ID3")).map(|old| vec![old.to_vec()]).unwrap_or_default();
    let version = options.id3v2_version.resolve(olds.first().map(Vec::as_slice));
    let frames = id3v2_frames(tags, &olds, version);
    // Même taille que l'ancien chunk si le tag y tient (remplissage).
    let same_size = old.filter(|old| old.len() >= 10 + frames.len()).map(|old| id3v2_tag(&frames, version, old.len() - 10));
    (id3v2_tag(&frames, version, frames.len() + options.padding), same_size)
}

/// Texte terminé par un zéro (sous-chunks INFO, DIIN).
fn info_list(tags: &Tags) -> Vec<u8> {
    let mut content = b"INFO".to_vec();
    let mut done: Vec<[u8; 4]> = Vec::new();
    for item in tags.items() {
        let Some(id) = riff_info_id(&item.key) else { continue };
        let value = match item.key {
            TagKey::TrackNumber => item.values.first().cloned(),
            _ => Some(item.values.join("; ")),
        };
        let Some(value) = value.filter(|value| !value.is_empty()) else { continue };
        if done.contains(&id) {
            continue;
        }
        done.push(id);
        let mut text = value.into_bytes();
        text.push(0);
        content.extend(Flavor::Riff.chunk(&id, &text));
    }
    content
}

fn dff_text(text: &str) -> Vec<u8> {
    let mut content = (text.len() as u32).to_be_bytes().to_vec();
    content.extend_from_slice(text.as_bytes());
    content
}

/// Nouveau contenu d'un chunk de tag d'origine (`None` : chunk supprimé, `Some(None)` :
/// chunk inchangé).
enum Replacement {
    Keep,
    Remove,
    With { content: Vec<u8>, same_size: Option<Vec<u8>> },
}

fn replacement(flavor: Flavor, chunk: &Chunk, content: &[u8], tags: &Tags, options: &WriteOptions, handled: &mut Vec<&'static str>) -> Replacement {
    let id = &chunk.id;
    match (flavor, id) {
        (Flavor::Riff | Flavor::Aiff | Flavor::Dff, b"id3 " | b"ID3 ") if !handled.contains(&"id3") => {
            handled.push("id3");
            let (content, same_size) = id3_content(tags, Some(content), options);
            Replacement::With { content, same_size }
        }
        (Flavor::Riff | Flavor::Aiff | Flavor::Dff, b"id3 " | b"ID3 ") => Replacement::Remove,
        (Flavor::Riff, b"LIST") if content.starts_with(b"INFO") => Replacement::With { content: info_list(tags), same_size: None },
        (Flavor::Aiff, b"NAME" | b"AUTH" | b"(c) " | b"ANNO") => {
            let key = match id {
                b"NAME" => TagKey::Title,
                b"AUTH" => TagKey::Artist,
                b"(c) " => TagKey::Copyright,
                _ => TagKey::Comment,
            };
            match tags.get(&key) {
                Some(value) => Replacement::With { content: value.as_bytes().to_vec(), same_size: None },
                None => Replacement::Remove,
            }
        }
        (Flavor::Dff, b"DIIN") => {
            let mut rebuilt = Vec::new();
            let mut position = 0usize;
            while position + 12 <= content.len() {
                let sub_id: [u8; 4] = content[position..position + 4].try_into().unwrap();
                let size = u64::from_be_bytes(content[position + 4..position + 12].try_into().unwrap()) as usize;
                let end = (position + 12 + size).min(content.len());
                match &sub_id {
                    b"DITI" | b"DIAR" => {}
                    _ => rebuilt.extend(Flavor::Dff.chunk(&sub_id, &content[position + 12..end])),
                }
                position = end + size % 2;
            }
            for (sub_id, key) in [(b"DIAR", TagKey::Artist), (b"DITI", TagKey::Title)] {
                if let Some(value) = tags.get(&key) {
                    rebuilt.extend(Flavor::Dff.chunk(sub_id, &dff_text(value)));
                }
            }
            Replacement::With { content: rebuilt, same_size: None }
        }
        (Flavor::Caf, b"info") if !handled.contains(&"info") => {
            handled.push("info");
            Replacement::With { content: caf_info(tags), same_size: None }
        }
        (Flavor::Caf, b"info") => Replacement::Remove,
        _ => Replacement::Keep,
    }
}

fn caf_info(tags: &Tags) -> Vec<u8> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let (mut track_done, mut done) = (false, Vec::new());
    for item in tags.items() {
        let values: Vec<&str> = item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect();
        if values.is_empty() {
            continue;
        }
        if matches!(item.key, TagKey::TrackNumber | TagKey::TrackTotal) {
            if !track_done {
                track_done = true;
                let value = match (tags.get(&TagKey::TrackNumber), tags.get(&TagKey::TrackTotal)) {
                    (Some(number), Some(total)) => format!("{number}/{total}"),
                    (Some(number), None) => number.to_string(),
                    _ => continue,
                };
                entries.push(("track number".into(), value));
            }
            continue;
        }
        let name = caf_info_name(&item.key);
        if done.contains(&name) || name.contains('\0') {
            continue;
        }
        done.push(name.clone());
        entries.push((name, values.join("; ")));
    }
    let mut content = (entries.len() as u32).to_be_bytes().to_vec();
    for (name, value) in entries {
        content.extend_from_slice(name.as_bytes());
        content.push(0);
        content.extend(value.replace('\0', " ").into_bytes());
        content.push(0);
    }
    content
}

/// WAV, AIFF, DFF et CAF.
pub(crate) fn write_chunk_tags(path: &Path, flavor: Flavor, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let container = read_range(&mut file, 0, flavor.container_len().min(len))?;
    let magic_ok = match flavor {
        Flavor::Riff => [b"RIFF", b"RF64", b"BW64"].iter().any(|magic| container.starts_with(*magic)),
        Flavor::Aiff => container.starts_with(b"FORM"),
        Flavor::Dff => container.starts_with(b"FRM8"),
        Flavor::Caf => container.starts_with(b"caff"),
    };
    if !magic_ok {
        // Par exemple un ID3v2 placé devant le conteneur.
        return Err(io::Error::new(io::ErrorKind::Unsupported, "Conteneur précédé d'autres données : écriture non prise en charge"));
    }
    let chunks = read_chunks(&mut file, flavor, 0, len)?;
    // Contenus de remplacement des chunks de tags (lus en mémoire, ils sont petits).
    let mut handled = Vec::new();
    let mut plan: Vec<Replacement> = Vec::with_capacity(chunks.len());
    for chunk in &chunks {
        let is_tag = matches!(&chunk.id, b"id3 " | b"ID3 " | b"LIST" | b"NAME" | b"AUTH" | b"(c) " | b"ANNO" | b"DIIN" | b"info");
        let content = if is_tag && chunk.content_len < (64 << 20) { read_range(&mut file, chunk.content, chunk.content_len)? } else { Vec::new() };
        plan.push(if is_tag { replacement(flavor, chunk, &content, tags, options, &mut handled) } else { Replacement::Keep });
    }
    drop(file);
    // Tag principal absent : ajouté.
    let primary = match flavor {
        Flavor::Caf => (!handled.contains(&"info")).then(|| (*b"info", caf_info(tags))),
        _ => (!handled.contains(&"id3")).then(|| (if flavor == Flavor::Riff { *b"id3 " } else { *b"ID3 " }, id3_content(tags, None, options).0)),
    };

    // Sur place : chaque chunk réécrit garde sa taille (ou un remplissage qui le suit l'absorbe).
    if primary.is_none() && !options.force_rewrite {
        let mut patches = Vec::new();
        let mut fits = true;
        let mut index = 0;
        while index < chunks.len() {
            let chunk = &chunks[index];
            match &plan[index] {
                Replacement::Keep => {}
                Replacement::Remove => {
                    match flavor.filler(chunk.total as usize) {
                        Some(filler) => patches.push((chunk.offset, filler)),
                        None => fits = false,
                    }
                }
                Replacement::With { content, same_size } => {
                    let bytes = flavor.chunk(&chunk.id, same_size.as_ref().unwrap_or(content));
                    let following = chunks.get(index + 1).filter(|next| matches!(plan[index + 1], Replacement::Keep) && matches!(&next.id, b"JUNK" | b"free"));
                    let room = chunk.total + following.map_or(0, |next| next.total);
                    if bytes.len() as u64 == chunk.total {
                        patches.push((chunk.offset, bytes));
                    } else if let Some(filler) = following.filter(|_| (bytes.len() as u64) < room).and_then(|_| flavor.filler((room - bytes.len() as u64) as usize)) {
                        patches.push((chunk.offset, [bytes, filler].concat()));
                        index += 1;
                    } else {
                        fits = false;
                    }
                }
            }
            index += 1;
        }
        if fits {
            if !patches.is_empty() {
                patch_in_place(path, &patches)?;
            }
            return Ok(WriteOutcome::InPlace);
        }
    }

    // Réécriture : chunks recopiés ou remplacés, puis le tag principal neuf.
    let mut body_len = 0u64;
    let mut pieces: Vec<Result<Vec<u8>, (u64, u64)>> = Vec::new();
    let mut previous_replaced = false;
    for (chunk, replacement) in chunks.iter().zip(&plan) {
        // Remplissage qui suivait un chunk réécrit : remplacé par le nouveau.
        let stale_filler = previous_replaced && matches!(&chunk.id, b"JUNK" | b"free");
        previous_replaced = !matches!(replacement, Replacement::Keep);
        if stale_filler {
            continue;
        }
        // CAF : le tag principal se place avant `data`.
        if flavor == Flavor::Caf && &chunk.id == b"data"
            && let Some((id, content)) = &primary
        {
            let bytes = flavor.chunk(id, content);
            let filler = flavor.filler(options.padding.max(12)).unwrap_or_default();
            body_len += (bytes.len() + filler.len()) as u64;
            pieces.push(Ok([bytes, filler].concat()));
        }
        match replacement {
            Replacement::Keep => {
                body_len += chunk.total;
                pieces.push(Err((chunk.offset, chunk.total)));
            }
            Replacement::Remove => {}
            Replacement::With { content, .. } => {
                let mut bytes = flavor.chunk(&chunk.id, content);
                if flavor == Flavor::Caf && &chunk.id == b"info" {
                    bytes.extend(flavor.filler(options.padding.max(12)).unwrap_or_default());
                }
                // Le LIST/INFO grandit avec les champs : un JUNK le suit pour la fois suivante.
                if flavor == Flavor::Riff && &chunk.id == b"LIST" {
                    bytes.extend(flavor.filler(INFO_PADDING).unwrap_or_default());
                }
                body_len += bytes.len() as u64;
                pieces.push(Ok(bytes));
            }
        }
    }
    if flavor != Flavor::Caf
        && let Some((id, content)) = &primary
    {
        let bytes = flavor.chunk(id, content);
        body_len += bytes.len() as u64;
        pieces.push(Ok(bytes));
    }
    let mut header = container.clone();
    // Taille du conteneur : ce qui suit son champ de taille (type de forme compris).
    let form_size = (body_len + flavor.container_len()).saturating_sub(flavor.chunk_header_len());
    match flavor {
        Flavor::Riff if &header[..4] == b"RIFF" => {
            let size = u32::try_from(form_size).map_err(|_| io::Error::new(io::ErrorKind::Unsupported, "WAV de plus de 4 Gio : utiliser RF64"))?;
            header[4..8].copy_from_slice(&size.to_le_bytes());
        }
        Flavor::Riff => {} // RF64 / BW64 : taille dans ds64, ci-dessous.
        Flavor::Aiff => header[4..8].copy_from_slice(&u32::try_from(form_size).map_err(|_| invalid("AIFF trop grand"))?.to_be_bytes()),
        Flavor::Dff => header[4..12].copy_from_slice(&form_size.to_be_bytes()),
        Flavor::Caf => {}
    }
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        output.write_all(&header)?;
        for piece in &pieces {
            match piece {
                Ok(bytes) => output.write_all(bytes)?,
                Err((offset, total)) => {
                    let chunk = chunks.iter().find(|chunk| chunk.offset == *offset).unwrap();
                    if flavor == Flavor::Riff && &chunk.id == b"ds64" && &header[..4] != b"RIFF" {
                        // Taille RIFF 64 bits mise à jour.
                        let mut ds64 = read_range(original, *offset, *total)?;
                        ds64[8..16].copy_from_slice(&form_size.to_le_bytes());
                        output.write_all(&ds64)?;
                    } else {
                        copy_range(original, *offset, *total, output)?;
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(WriteOutcome::Rewritten)
}

/// DSF : ID3v2 en fin de fichier, à la position donnée par l'en-tête `DSD `.
pub(crate) fn write_dsf_tags(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut header = read_range(&mut file, 0, 28)?;
    if &header[..4] != b"DSD " {
        return Err(invalid("En-tête DSF absent"));
    }
    let pointer = u64::from_le_bytes(header[20..28].try_into().unwrap());
    let tag_start = if pointer > 0 && pointer < len { pointer } else { len };
    let old = (tag_start < len).then(|| read_range(&mut file, tag_start, len - tag_start)).transpose()?;
    drop(file);
    let (tag, same_size) = id3_content(tags, old.as_deref(), options);
    if let Some(same_size) = same_size.filter(|_| !options.force_rewrite) {
        patch_in_place(path, &[(tag_start, same_size)])?;
        return Ok(WriteOutcome::InPlace);
    }
    header[12..20].copy_from_slice(&(tag_start + tag.len() as u64).to_le_bytes());
    header[20..28].copy_from_slice(&tag_start.to_le_bytes());
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        output.write_all(&header)?;
        copy_range(original, 28, tag_start - 28, output)?;
        output.write_all(&tag)
    })?;
    Ok(WriteOutcome::Rewritten)
}
