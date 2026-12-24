//! Écriture des tags iTunes d'un fichier MP4 (`moov/udta/meta/ilst`).
//!
//! `moov` est relu en mémoire et reconstruit : `ilst` remplacée, `udta`, `meta` et `hdlr`
//! créés s'ils manquent, les autres boxes recopiées telles quelles. Un `free` placé dans
//! `meta` après `ilst` sert de remplissage.
//!
//! - Sur place : `moov` garde sa taille, la différence étant absorbée par ce remplissage
//!   (et par un `free` qui suivrait `moov`) ; aucune position ne change.
//! - Sinon, réécriture : si `moov` précède les données, toutes les positions de chunks
//!   (`stco`, `co64`) situées après lui sont décalées. Les fichiers fragmentés (`moof`) ne
//!   sont réécrits que si `moov` les suit.
//!
//! Items : atomes iTunes (`©nam`, `aART`, `trkn`, `disk`, `tmpo`, `cpil`, `covr`…), champs
//! libres `----` (`com.apple.iTunes`, noms de Picard). Un atome inconnu (`stik`, `rtng`,
//! `plID`…) ou un champ libre resté inchangé est recopié brut, avec son type d'origine ; un
//! atome que la lecture ne sait pas représenter est toujours recopié.

use super::mp4_ilst_reader::{children, text};
use crate::tags::tag_keys::{id3v2_txxx_description, mp4_integer_atom, mp4_item_atom};
use crate::tags::tag_model::{PictureKind, TagKey, Tags};
use crate::tags::write::file_rewrite::{copy_range, patch_in_place, read_range, rewrite_atomically};
use crate::tags::write::{WriteOptions, WriteOutcome, picture_bytes};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// `moov` plus grand refusé.
const MAX_MOOV: u64 = 256 << 20;

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn data_box(data_type: u32, value: &[u8]) -> Vec<u8> {
    let mut payload = data_type.to_be_bytes().to_vec();
    payload.extend_from_slice(&[0; 4]);
    payload.extend_from_slice(value);
    mp4_box(b"data", &payload)
}

fn free_box(size: usize) -> Vec<u8> {
    let mut out = (size as u32).to_be_bytes().to_vec();
    out.extend_from_slice(b"free");
    out.resize(size, 0);
    out
}

/// Box de premier niveau : (type, position, taille de l'en-tête, taille totale).
type TopBox = ([u8; 4], u64, u64, u64);

fn top_level(file: &mut File, len: u64) -> io::Result<Vec<TopBox>> {
    let mut boxes = Vec::new();
    let mut position = 0u64;
    while position + 8 <= len {
        let header = read_range(file, position, 8)?;
        let kind: [u8; 4] = header[4..].try_into().unwrap();
        let (size, header_len) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => (len - position, 8),
            1 => (u64::from_be_bytes(read_range(file, position + 8, 8)?.try_into().unwrap()), 16),
            size => (u64::from(size), 8),
        };
        if size < header_len || position + size > len {
            break;
        }
        boxes.push((kind, position, header_len, size));
        position += size;
    }
    Ok(boxes)
}

/// Item d'origine de l'`ilst` : nom de champ libre éventuel, valeurs lues, octets bruts.
struct OldItem {
    atom: [u8; 4],
    name: Option<String>,
    values: Vec<String>,
    raw: Vec<u8>,
    /// Type de la première donnée (pour réécrire un entier en entier).
    data_type: Option<(u32, usize)>,
}

fn old_items(ilst: &[u8]) -> Vec<OldItem> {
    let mut items = Vec::new();
    let mut rest = ilst;
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        if size < 8 || size > rest.len() {
            break;
        }
        let atom: [u8; 4] = rest[4..8].try_into().unwrap();
        let payload = &rest[8..size];
        let mut item = OldItem { atom, name: None, values: Vec::new(), raw: rest[..size].to_vec(), data_type: None };
        for (kind, content) in children(payload) {
            match &kind {
                b"name" => item.name = content.get(4..).map(|name| String::from_utf8_lossy(name).into_owned()),
                b"data" if content.len() >= 8 => {
                    let data_type = u32::from_be_bytes(content[..4].try_into().unwrap()) & 0x00FF_FFFF;
                    item.data_type.get_or_insert((data_type, content.len() - 8));
                    item.values.extend(text(data_type, &content[8..]).filter(|value| !value.is_empty()));
                }
                _ => {}
            }
        }
        items.push(item);
        rest = &rest[size..];
    }
    items
}

/// Atome nommé par un champ `Native` (caractères Latin-1 ; `©` est 0xA9).
fn atom_of(name: &str) -> Option<[u8; 4]> {
    let bytes: Vec<u8> = name.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect::<Option<_>>()?;
    bytes.try_into().ok()
}

fn freeform(name: &str, values: &[&str]) -> Vec<u8> {
    let mut payload = mp4_box(b"mean", b"\0\0\0\0com.apple.iTunes");
    let mut name_box = vec![0u8; 4];
    name_box.extend_from_slice(name.as_bytes());
    payload.extend(mp4_box(b"name", &name_box));
    for value in values {
        payload.extend(data_box(1, value.as_bytes()));
    }
    mp4_box(b"----", &payload)
}

fn number_pair(tags: &Tags, number: &TagKey, total: &TagKey, len: usize) -> Option<Vec<u8>> {
    let parse = |key: &TagKey| tags.get(key).and_then(|value| value.trim().parse::<u16>().ok()).unwrap_or(0);
    let (number, total) = (parse(number), parse(total));
    if number == 0 && total == 0 {
        return None;
    }
    let mut value = vec![0, 0];
    value.extend_from_slice(&number.to_be_bytes());
    value.extend_from_slice(&total.to_be_bytes());
    value.resize(len, 0);
    Some(value)
}

/// Entier gros-boutiste sur `len` octets.
fn integer(value: &str, len: usize) -> Option<Vec<u8>> {
    let number: i64 = match value.trim() {
        "true" => 1,
        "false" => 0,
        other => other.parse().ok()?,
    };
    Some(number.to_be_bytes()[8 - len..].to_vec())
}

/// Nouvelle `ilst` (contenu, sans en-tête).
fn build_ilst(tags: &Tags, old: &[OldItem]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pairs_done = [false; 2];
    for item in tags.items() {
        let values: Vec<&str> = item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect();
        if values.is_empty() {
            continue;
        }
        let key = &item.key;
        let pairs = [(TagKey::TrackNumber, TagKey::TrackTotal, b"trkn", 8), (TagKey::DiscNumber, TagKey::DiscTotal, b"disk", 6)];
        if let Some(index) = pairs.iter().position(|(number, total, _, _)| key == number || key == total) {
            if !pairs_done[index] {
                pairs_done[index] = true;
                let (number, total, atom, len) = &pairs[index];
                if let Some(value) = number_pair(tags, number, total, *len) {
                    out.extend(mp4_box(atom, &data_box(0, &value)));
                }
            }
            continue;
        }
        if let Some(atom) = mp4_item_atom(key) {
            let mut payload = Vec::new();
            match mp4_integer_atom(&atom) {
                Some(len) => payload.extend(values.first().and_then(|value| integer(value, len)).map(|value| data_box(21, &value)).unwrap_or_default()),
                None => {
                    for value in &values {
                        payload.extend(data_box(1, value.as_bytes()));
                    }
                }
            }
            if !payload.is_empty() {
                out.extend(mp4_box(&atom, &payload));
            }
            continue;
        }
        let owned: Vec<String> = values.iter().map(|value| (*value).to_string()).collect();
        if let TagKey::Native(name) = key {
            // Atome d'origine (inconnu du modèle) : brut s'il n'a pas changé, sinon réécrit
            // avec son type entier ou en texte.
            if let Some(original) = old.iter().find(|old| old.name.is_none() && atom_of(name) == Some(old.atom)) {
                if original.values == owned {
                    out.extend_from_slice(&original.raw);
                } else {
                    let payload: Vec<u8> = match original.data_type {
                        Some((21 | 22 | 0, len @ (1 | 2 | 4 | 8))) if values.iter().all(|value| integer(value, len).is_some()) => {
                            let data_type = original.data_type.unwrap().0;
                            values.iter().flat_map(|value| data_box(data_type, &integer(value, len).unwrap())).collect()
                        }
                        _ => values.iter().flat_map(|value| data_box(1, value.as_bytes())).collect(),
                    };
                    out.extend(mp4_box(&original.atom, &payload));
                }
                continue;
            }
            if let Some(original) = old.iter().find(|old| old.name.as_deref() == Some(name.as_str()) && old.values == owned) {
                out.extend_from_slice(&original.raw);
                continue;
            }
        }
        let name = match key {
            TagKey::Native(name) => name.clone(),
            other => id3v2_txxx_description(other),
        };
        // Champ libre d'origine inchangé (garde son `mean` et ses types).
        match old.iter().find(|old| old.name.as_deref().is_some_and(|old_name| old_name.eq_ignore_ascii_case(&name)) && old.values == owned) {
            Some(original) => out.extend_from_slice(&original.raw),
            None => out.extend(freeform(&name, &values)),
        }
    }
    let mut covers = Vec::new();
    // La pochette avant d'abord (relue comme telle), puis les autres dans leur ordre.
    let front = tags.pictures.iter().position(|picture| picture.kind == PictureKind::FrontCover);
    let ordered = front.into_iter().chain((0..tags.pictures.len()).filter(|&index| Some(index) != front));
    for picture in ordered.map(|index| &tags.pictures[index]) {
        let data = picture_bytes(&picture.data);
        let data_type = match crate::tags::id3::picture_mime(&picture.mime, data).as_str() {
            "image/png" => 14,
            "image/bmp" => 27,
            "image/gif" => 12,
            _ => 13,
        };
        covers.extend(data_box(data_type, data));
    }
    if !covers.is_empty() {
        out.extend(mp4_box(b"covr", &covers));
    }
    // Atomes que la lecture ne représente pas (données binaires) : toujours recopiés.
    for original in old {
        let managed = matches!(&original.atom, b"trkn" | b"disk" | b"gnre" | b"covr") || mp4_item_atom_known(&original.atom);
        if !managed && original.values.is_empty() {
            out.extend_from_slice(&original.raw);
        }
    }
    out
}

fn mp4_item_atom_known(atom: &[u8; 4]) -> bool {
    crate::tags::tag_keys::mp4_item_key(atom) != TagKey::Native(atom.iter().map(|&byte| char::from(byte)).collect())
}

/// `meta` : FullBox en MP4, simple box en QuickTime (son premier enfant est alors `hdlr`).
fn meta_prefix_len(meta: &[u8]) -> usize {
    if meta.get(4..8) == Some(b"hdlr") { 0 } else { 4 }
}

fn hdlr_mdir() -> Vec<u8> {
    let mut payload = vec![0u8; 8];
    payload.extend_from_slice(b"mdirappl");
    payload.extend_from_slice(&[0; 9]);
    mp4_box(b"hdlr", &payload)
}

/// Contenu de `meta` reconstruit, avec `padding` octets de `free` (0 : aucun).
fn rebuild_meta(meta: Option<&[u8]>, ilst: &[u8], padding: usize) -> Vec<u8> {
    let (prefix, body) = match meta {
        Some(meta) => meta.split_at(meta_prefix_len(meta).min(meta.len())),
        None => (&[0u8, 0, 0, 0][..], &[][..]),
    };
    let mut out = prefix.to_vec();
    let mut has_hdlr = false;
    let mut placed = false;
    let mut kept = Vec::new();
    for (kind, content) in children(body) {
        match &kind {
            b"hdlr" => {
                has_hdlr = true;
                kept.push(mp4_box(&kind, content));
            }
            b"ilst" => {
                kept.push(mp4_box(b"ilst", ilst));
                placed = true;
            }
            b"free" | b"skip" => {}
            _ => kept.push(mp4_box(&kind, content)),
        }
    }
    if !has_hdlr {
        out.extend(hdlr_mdir());
    }
    for bytes in kept {
        out.extend(bytes);
    }
    if !placed {
        out.extend(mp4_box(b"ilst", ilst));
    }
    if padding > 0 {
        out.extend(free_box(padding));
    }
    out
}

fn is_tag_meta(meta: &[u8]) -> bool {
    children(&meta[meta_prefix_len(meta).min(meta.len())..]).any(|(kind, _)| &kind == b"ilst")
}

/// `moov` reconstruit (box complète) avec la nouvelle `ilst` et `padding` octets de `free`.
fn rebuild_moov(moov: &[u8], ilst: &[u8], padding: usize) -> Vec<u8> {
    let mut content = Vec::new();
    let mut udta_done = false;
    for (kind, child) in children(moov) {
        if &kind == b"udta" && !udta_done {
            udta_done = true;
            let mut udta = Vec::new();
            let mut meta_done = false;
            for (kind, grandchild) in children(child) {
                if &kind == b"meta" && !meta_done && (is_tag_meta(grandchild) || !children(child).any(|(kind, other)| &kind == b"meta" && is_tag_meta(other))) {
                    meta_done = true;
                    udta.extend(mp4_box(b"meta", &rebuild_meta(Some(grandchild), ilst, padding)));
                } else if !matches!(&kind, b"free" | b"skip") {
                    udta.extend(mp4_box(&kind, grandchild));
                }
            }
            if !meta_done {
                udta.extend(mp4_box(b"meta", &rebuild_meta(None, ilst, padding)));
            }
            content.extend(mp4_box(b"udta", &udta));
        } else if &kind == b"meta" && is_tag_meta(child) {
            // Tags placés dans moov/meta : déplacés dans udta.
        } else {
            content.extend(mp4_box(&kind, child));
        }
    }
    if !udta_done {
        content.extend(mp4_box(b"udta", &mp4_box(b"meta", &rebuild_meta(None, ilst, padding))));
    }
    mp4_box(b"moov", &content)
}

/// Ancienne `ilst` : moov/udta/meta/ilst, sinon moov/meta/ilst.
fn ilst_in_meta(meta: &[u8]) -> Option<&[u8]> {
    children(&meta[meta_prefix_len(meta).min(meta.len())..]).find(|(kind, _)| kind == b"ilst").map(|(_, ilst)| ilst)
}

fn find_ilst(moov: &[u8]) -> Option<&[u8]> {
    let in_meta = ilst_in_meta;
    children(moov)
        .filter(|(kind, _)| kind == b"udta")
        .flat_map(|(_, udta)| children(udta).filter(|(kind, _)| kind == b"meta"))
        .find_map(|(_, meta)| in_meta(meta))
        .or_else(|| children(moov).filter(|(kind, _)| kind == b"meta").find_map(|(_, meta)| in_meta(meta)))
}

/// Décale de `delta` les positions de chunks au moins égales à `from` (moov/trak/…/stbl).
fn shift_chunk_offsets(moov: &mut [u8], from: u64, delta: i64) -> io::Result<()> {
    fn walk(bytes: &mut [u8], depth: usize, from: u64, delta: i64) -> io::Result<()> {
        let mut position = 0;
        while position + 8 <= bytes.len() {
            let size = u32::from_be_bytes(bytes[position..position + 4].try_into().unwrap()) as usize;
            if size < 8 || position + size > bytes.len() {
                break;
            }
            let kind: [u8; 4] = bytes[position + 4..position + 8].try_into().unwrap();
            let payload = &mut bytes[position + 8..position + size];
            match &kind {
                b"trak" | b"mdia" | b"minf" | b"stbl" if depth < 4 => walk(payload, depth + 1, from, delta)?,
                b"stco" | b"co64" if payload.len() >= 8 => {
                    let wide = &kind == b"co64";
                    let count = u32::from_be_bytes(payload[4..8].try_into().unwrap()) as usize;
                    let width = if wide { 8 } else { 4 };
                    for index in 0..count {
                        let at = 8 + index * width;
                        let Some(entry) = payload.get_mut(at..at + width) else { break };
                        let offset = if wide { u64::from_be_bytes(entry.try_into().unwrap()) } else { u64::from(u32::from_be_bytes(entry.try_into().unwrap())) };
                        if offset < from {
                            continue;
                        }
                        let shifted = offset.checked_add_signed(delta).ok_or_else(|| unsupported("Position de chunk MP4 négative"))?;
                        if wide {
                            entry.copy_from_slice(&shifted.to_be_bytes());
                        } else {
                            let shifted = u32::try_from(shifted).map_err(|_| unsupported("Position de chunk au-delà de 4 Gio dans stco"))?;
                            entry.copy_from_slice(&shifted.to_be_bytes());
                        }
                    }
                }
                _ => {}
            }
            position += size;
        }
        Ok(())
    }
    walk(&mut moov[8..], 0, from, delta)
}

pub(crate) fn write_mp4_tags(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let boxes = top_level(&mut file, len)?;
    let index = boxes.iter().position(|(kind, ..)| kind == b"moov").ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Box moov absente"))?;
    let (_, moov_start, header_len, moov_size) = boxes[index];
    if moov_size > MAX_MOOV {
        return Err(unsupported("Box moov trop grande"));
    }
    let moov_raw = read_range(&mut file, moov_start, moov_size)?;
    drop(file);
    let moov_content = &moov_raw[header_len as usize..];
    let old = find_ilst(moov_content).map(old_items).unwrap_or_default();
    let ilst = build_ilst(tags, &old);
    let core = rebuild_moov(moov_content, &ilst, 0).len();

    // Sur place : moov et un éventuel free qui le suit forment l'espace disponible.
    let following_free = boxes.get(index + 1).filter(|(kind, ..)| matches!(kind, b"free" | b"skip")).map_or(0, |&(.., size)| size);
    let available = (moov_size + following_free) as usize;
    if !options.force_rewrite && header_len == 8 {
        let padding = match available.checked_sub(core) {
            Some(0) => Some(0),
            Some(rest) if rest >= 8 && rest <= u32::MAX as usize => Some(rest),
            _ => None,
        };
        if let Some(padding) = padding {
            let moov = rebuild_moov(moov_content, &ilst, padding);
            debug_assert_eq!(moov.len(), available);
            patch_in_place(path, &[(moov_start, moov)])?;
            return Ok(WriteOutcome::InPlace);
        }
    }

    let fragmented = boxes.iter().any(|(kind, ..)| kind == b"moof");
    let data_after = boxes[index + 1..].iter().any(|(kind, ..)| matches!(kind, b"mdat" | b"moof"));
    if fragmented && data_after {
        return Err(unsupported("MP4 fragmenté : tags trop grands pour l'espace libre"));
    }
    let mut moov = rebuild_moov(moov_content, &ilst, options.padding.max(8));
    let moov_end = moov_start + moov_size;
    let delta = moov.len() as i64 - moov_size as i64;
    shift_chunk_offsets(&mut moov, moov_end, delta)?;
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        copy_range(original, 0, moov_start, output)?;
        output.write_all(&moov)?;
        copy_range(original, moov_end, len - moov_end, output)
    })?;
    Ok(WriteOutcome::Rewritten)
}
