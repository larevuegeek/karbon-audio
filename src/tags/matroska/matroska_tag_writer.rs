//! Écriture des tags Matroska et WebM.
//!
//! Nouvel élément `Tags` : un `Tag` d'album (niveau 50 : `TITLE` = album, `ARTIST` =
//! artiste de l'album, `PART_NUMBER` = disque, `TOTAL_PARTS` = pistes), un de coffret
//! (niveau 60 : nombre de disques) et un de piste (niveau 30 : le reste). Les tris sont des
//! `SORT_WITH` imbriqués. Des tags d'origine visant une piste par son UID, seules les
//! statistiques de mkvmerge et FFmpeg (`DURATION`, `BPS`…) sont gardées, leurs autres champs
//! ayant été lus avec les autres ; ceux qui visent un chapitre, une édition ou une pièce
//! jointe sont recopiés. Les images deviennent des pièces jointes (`cover.jpg`…) ; les autres
//! pièces jointes (polices…) sont recopiées. Le titre du segment (`Info/Title`) et le nom de
//! la piste audio sont mis à jour s'ils tiennent dans la place des anciens, retirés sinon.
//!
//! Sur place quand le nouvel élément tient dans l'ancien et le `Void` qui le suit. Sinon
//! réécriture sans rien décaler : l'ancien élément devient un `Void`, le nouveau est ajouté
//! en fin de segment (après les pièces jointes, suivi d'un `Void` de remplissage), le SeekHead et la taille du segment
//! sont mis à jour. Les clusters ne bougent pas : Cues et positions restent justes.

use crate::decoder::md5::Md5;
use crate::source::format::matroska::ebml::{UNKNOWN_SIZE, children, read_header, string, uint};
use crate::tags::tag_model::{PictureKind, TagKey, Tags};
use crate::tags::write::file_rewrite::{copy_range, patch_in_place, read_range, rewrite_atomically};
use crate::tags::write::{WriteOptions, WriteOutcome, picture_bytes};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const SEGMENT_TITLE: u32 = 0x7BA9;
const CLUSTER: u32 = 0x1F43_B675;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_TYPE: u32 = 0x83;
const TRACK_NAME: u32 = 0x536E;
const TAGS: u32 = 0x1254_C367;
const TAG: u32 = 0x7373;
const TARGETS: u32 = 0x63C0;
const TARGET_TYPE_VALUE: u32 = 0x68CA;
const TARGET_TYPE: u32 = 0x63CA;
const TAG_TRACK_UID: u32 = 0x63C5;
const TAG_EDITION_UID: u32 = 0x63C9;
const TAG_CHAPTER_UID: u32 = 0x63C4;
const TAG_ATTACHMENT_UID: u32 = 0x63C6;
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;
const ATTACHMENTS: u32 = 0x1941_A469;
const ATTACHED_FILE: u32 = 0x61A7;
const FILE_DESCRIPTION: u32 = 0x467E;
const FILE_NAME: u32 = 0x466E;
const FILE_MIME_TYPE: u32 = 0x4660;
const FILE_DATA: u32 = 0x465C;
const FILE_UID: u32 = 0x46AE;
const VOID: u32 = 0xEC;

/// Éléments de premier niveau parcourus au plus avant le premier cluster.
const MAX_TOP_LEVEL: usize = 256;
/// Éléments de tags plus grands refusés.
const MAX_ELEMENT: u64 = 256 << 20;

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// Taille EBML minimale (vint) ; la valeur « tout à 1 » est réservée à la taille inconnue.
fn size_vint(size: u64) -> Vec<u8> {
    let len = (1..=8).find(|&len| size < (1u64 << (7 * len)) - 1).unwrap_or(8);
    let mut bytes = size.to_be_bytes()[8 - len..].to_vec();
    bytes[0] |= 0x80 >> (len - 1);
    bytes
}

fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|&byte| byte == 0).collect();
    out.extend(size_vint(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn uint_element(id: u32, value: u64) -> Vec<u8> {
    let bytes: Vec<u8> = value.to_be_bytes().into_iter().skip_while(|&byte| byte == 0).collect();
    element(id, if bytes.is_empty() { &[0] } else { &bytes })
}

/// `Void` de `total` octets exactement (2 au moins).
fn void(total: usize) -> Option<Vec<u8>> {
    (1..=8usize).find_map(|len| {
        let size = total.checked_sub(1 + len)? as u64;
        if size >= (1u64 << (7 * len)) - 1 {
            return None;
        }
        let mut header = vec![0xEC];
        let mut bytes = size.to_be_bytes()[8 - len..].to_vec();
        bytes[0] |= 0x80 >> (len - 1);
        header.extend(bytes);
        header.resize(total, 0);
        Some(header)
    })
}

/// Élément lu : position, longueur d'en-tête, taille du contenu.
#[derive(Clone, Copy)]
struct Located {
    id: u32,
    position: u64,
    header_len: u64,
    size: u64,
}

impl Located {
    fn end(&self) -> u64 {
        self.position + self.header_len + self.size
    }

    fn total(&self) -> u64 {
        self.header_len + self.size
    }
}

fn located_at(file: &mut File, position: u64) -> io::Result<Option<Located>> {
    file.seek(SeekFrom::Start(position))?;
    Ok(match read_header(file) {
        Ok(Some((id, size, header_len))) => Some(Located { id, position, header_len, size }),
        _ => None,
    })
}

fn content_of(file: &mut File, element: &Located) -> io::Result<Vec<u8>> {
    if element.size > MAX_ELEMENT {
        return Err(unsupported("Élément Matroska trop grand"));
    }
    read_range(file, element.position + element.header_len, element.size)
}

/// Nom Matroska d'un champ et son niveau (50 album, 60 coffret, 30 piste).
fn tag_name(key: &TagKey) -> (String, u64) {
    let (name, level) = match key {
        TagKey::Album => ("TITLE", 50),
        TagKey::AlbumArtist => ("ARTIST", 50),
        TagKey::DiscNumber => ("PART_NUMBER", 50),
        TagKey::TrackTotal => ("TOTAL_PARTS", 50),
        TagKey::ReplayGainAlbumGain => ("REPLAYGAIN_GAIN", 50),
        TagKey::ReplayGainAlbumPeak => ("REPLAYGAIN_PEAK", 50),
        TagKey::DiscTotal => ("TOTAL_PARTS", 60),
        TagKey::Title => ("TITLE", 30),
        TagKey::Artist => ("ARTIST", 30),
        TagKey::TrackNumber => ("PART_NUMBER", 30),
        TagKey::ReplayGainTrackGain => ("REPLAYGAIN_GAIN", 30),
        TagKey::ReplayGainTrackPeak => ("REPLAYGAIN_PEAK", 30),
        TagKey::Date => ("DATE_RELEASED", 30),
        TagKey::CatalogNumber => ("CATALOG_NUMBER", 30),
        TagKey::Mixer => ("MIXED_BY", 30),
        TagKey::Remixer => ("REMIXED_BY", 30),
        TagKey::EncoderSettings => ("ENCODER_SETTINGS", 30),
        TagKey::Native(name) => return (name.clone(), 30),
        other => (other.name(), 30),
    };
    (name.to_string(), level)
}

/// Champ dont la valeur est le tri d'un autre : (champ parent).
fn sorted_parent(key: &TagKey) -> Option<TagKey> {
    match key {
        TagKey::TitleSort => Some(TagKey::Title),
        TagKey::ArtistSort => Some(TagKey::Artist),
        TagKey::AlbumSort => Some(TagKey::Album),
        TagKey::AlbumArtistSort => Some(TagKey::AlbumArtist),
        TagKey::ComposerSort => Some(TagKey::Composer),
        _ => None,
    }
}

fn simple_tag(name: &str, value: &str, nested: &[Vec<u8>]) -> Vec<u8> {
    let mut content = element(TAG_NAME, name.as_bytes());
    content.extend(element(TAG_STRING, value.as_bytes()));
    content.extend(nested.concat());
    element(SIMPLE_TAG, &content)
}

fn tag_element(level: u64, target_type: &str, simple_tags: &[Vec<u8>]) -> Vec<u8> {
    let mut content = element(TARGETS, &[uint_element(TARGET_TYPE_VALUE, level), element(TARGET_TYPE, target_type.as_bytes())].concat());
    content.extend(simple_tags.concat());
    element(TAG, &content)
}

fn is_statistic(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(upper.as_str(), "DURATION" | "BPS" | "NUMBER_OF_FRAMES" | "NUMBER_OF_BYTES") || upper.starts_with("_STATISTICS")
}

/// `Tag` d'origine à garder : ceux qui visent un chapitre, une édition ou une pièce jointe,
/// et les statistiques de ceux qui visent une piste.
fn preserved_tag(tag: &[u8]) -> Option<Vec<u8>> {
    let targets = children(tag).find(|&(id, _)| id == TARGETS).map_or(&[][..], |(_, targets)| targets);
    let ids: Vec<u32> = children(targets).map(|(id, _)| id).collect();
    if ids.iter().any(|id| matches!(*id, TAG_EDITION_UID | TAG_CHAPTER_UID | TAG_ATTACHMENT_UID)) {
        return Some(element(TAG, tag));
    }
    if !ids.contains(&TAG_TRACK_UID) {
        return None;
    }
    let statistics: Vec<Vec<u8>> = children(tag)
        .filter(|&(id, simple)| id == SIMPLE_TAG && children(simple).any(|(child, name)| child == TAG_NAME && is_statistic(&string(name))))
        .map(|(_, simple)| element(SIMPLE_TAG, simple))
        .collect();
    (!statistics.is_empty()).then(|| element(TAG, &[element(TARGETS, targets), statistics.concat()].concat()))
}

fn build_tags(tags: &Tags, preserved: &[Vec<u8>]) -> Vec<u8> {
    let mut levels: [(u64, &str, Vec<Vec<u8>>); 3] = [(60, "VOLUME", Vec::new()), (50, "ALBUM", Vec::new()), (30, "TRACK", Vec::new())];
    for item in tags.items() {
        let values: Vec<&str> = item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect();
        if values.is_empty() {
            continue;
        }
        // Tri imbriqué sous son champ, s'il est présent.
        if let Some(parent) = sorted_parent(&item.key)
            && tags.get(&parent).is_some()
        {
            continue;
        }
        let (name, level) = tag_name(&item.key);
        let sort = [TagKey::TitleSort, TagKey::ArtistSort, TagKey::AlbumSort, TagKey::AlbumArtistSort, TagKey::ComposerSort]
            .into_iter()
            .find(|sort| sorted_parent(sort).as_ref() == Some(&item.key))
            .and_then(|sort| tags.get(&sort).map(str::to_string));
        let slot = levels.iter_mut().find(|(known, ..)| *known == level).unwrap();
        for (index, value) in values.iter().enumerate() {
            let nested: Vec<Vec<u8>> = sort.iter().filter(|_| index == 0).map(|sort| simple_tag("SORT_WITH", sort, &[])).collect();
            slot.2.push(simple_tag(&name, value, &nested));
        }
    }
    let mut content = Vec::new();
    for (level, target_type, simple_tags) in &levels {
        if !simple_tags.is_empty() {
            content.extend(tag_element(*level, target_type, simple_tags));
        }
    }
    content.extend(preserved.concat());
    element(TAGS, &content)
}

/// Pièce jointe image de l'original : (données, élément complet).
fn attached_files(attachments: &[u8]) -> Vec<(bool, Vec<u8>, Vec<u8>)> {
    children(attachments)
        .filter(|&(id, _)| id == ATTACHED_FILE)
        .map(|(_, file)| {
            let mime = children(file).find(|&(id, _)| id == FILE_MIME_TYPE).map(|(_, mime)| string(mime)).unwrap_or_default();
            let data = children(file).find(|&(id, _)| id == FILE_DATA).map(|(_, data)| data.to_vec()).unwrap_or_default();
            (mime.starts_with("image/"), data, element(ATTACHED_FILE, file))
        })
        .collect()
}

fn build_attachments(tags: &Tags, old: &[(bool, Vec<u8>, Vec<u8>)]) -> Option<Vec<u8>> {
    let mut content: Vec<u8> = old.iter().filter(|(image, ..)| !image).flat_map(|(_, _, raw)| raw.iter().copied()).collect();
    for (index, picture) in tags.pictures.iter().enumerate() {
        let data = picture_bytes(&picture.data);
        let mime = crate::tags::id3::picture_mime(&picture.mime, data);
        let extension = match mime.as_str() {
            "image/png" => "png",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            _ => "jpg",
        };
        let stem = if picture.kind == PictureKind::FrontCover && index == tags.pictures.iter().position(|other| other.kind == PictureKind::FrontCover).unwrap_or(usize::MAX) {
            "cover".to_string()
        } else {
            format!("picture-{}", index + 1)
        };
        let mut md5 = Md5::new();
        md5.update(data);
        let uid = u64::from_be_bytes(md5.finish()[..8].try_into().unwrap()).max(1);
        let mut file = Vec::new();
        if !picture.description.is_empty() {
            file.extend(element(FILE_DESCRIPTION, picture.description.as_bytes()));
        }
        file.extend(element(FILE_NAME, format!("{stem}.{extension}").as_bytes()));
        file.extend(element(FILE_MIME_TYPE, mime.as_bytes()));
        file.extend(element(FILE_DATA, data));
        file.extend(uint_element(FILE_UID, uid));
        content.extend(element(ATTACHED_FILE, &file));
    }
    (!content.is_empty()).then(|| element(ATTACHMENTS, &content))
}

/// Entrées d'un SeekHead : (identifiant visé, position relative au segment).
fn seek_entries(content: &[u8]) -> Vec<(u32, u64)> {
    children(content)
        .filter(|&(id, _)| id == SEEK)
        .filter_map(|(_, seek)| {
            let target = children(seek).find(|&(id, _)| id == SEEK_ID).map(|(_, id)| uint(id) as u32)?;
            let position = children(seek).find(|&(id, _)| id == SEEK_POSITION).map(|(_, position)| uint(position))?;
            Some((target, position))
        })
        .collect()
}

fn seek_head(entries: &[(u32, u64)]) -> Vec<u8> {
    let content: Vec<u8> = entries
        .iter()
        .flat_map(|&(target, position)| {
            let id: Vec<u8> = target.to_be_bytes().into_iter().skip_while(|&byte| byte == 0).collect();
            element(SEEK, &[element(SEEK_ID, &id), uint_element(SEEK_POSITION, position)].concat())
        })
        .collect();
    element(SEEK_HEAD, &content)
}

/// Remplace `bytes` dans une zone de `room` octets, le reste en `Void`.
fn fill(bytes: Vec<u8>, room: u64) -> Option<Vec<u8>> {
    let rest = room.checked_sub(bytes.len() as u64)? as usize;
    match rest {
        0 => Some(bytes),
        rest => Some([bytes, void(rest)?].concat()),
    }
}

/// Élément suivi d'un éventuel `Void` : longueur disponible.
fn room_after(file: &mut File, element: &Located, segment_end: u64) -> io::Result<u64> {
    let mut room = element.total();
    if element.end() < segment_end
        && let Some(next) = located_at(file, element.end())?.filter(|next| next.id == VOID && next.end() <= segment_end)
    {
        room += next.total();
    }
    Ok(room)
}

pub(crate) fn write_matroska_tags(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let ebml = located_at(&mut file, 0)?.filter(|element| element.id == EBML).ok_or_else(|| unsupported("En-tête EBML absent"))?;
    let segment = located_at(&mut file, ebml.end())?.filter(|element| element.id == SEGMENT).ok_or_else(|| unsupported("Segment Matroska absent"))?;
    let segment_data = segment.position + segment.header_len;
    let unknown_size = segment.size == UNKNOWN_SIZE;
    let segment_end = if unknown_size { len } else { segment.end() };
    if segment_end != len {
        return Err(unsupported("Matroska : données après le segment"));
    }

    // Éléments de premier niveau jusqu'au premier cluster, et ceux que désigne le SeekHead.
    let mut top: Vec<Located> = Vec::new();
    let mut position = segment_data;
    for _ in 0..MAX_TOP_LEVEL {
        let Some(found) = located_at(&mut file, position)?.filter(|_| position < segment_end) else { break };
        if found.id == CLUSTER || found.size == UNKNOWN_SIZE {
            break;
        }
        top.push(found);
        position = found.end();
    }
    let mut seek_heads: Vec<Located> = top.iter().copied().filter(|element| element.id == SEEK_HEAD).collect();
    let mut entries: Vec<(u32, u64)> = Vec::new();
    let mut index = 0;
    while index < seek_heads.len() {
        let content = content_of(&mut file, &seek_heads[index])?;
        for (target, relative) in seek_entries(&content) {
            entries.push((target, relative));
            if target == SEEK_HEAD
                && let Some(other) = located_at(&mut file, segment_data + relative)?.filter(|other| other.id == SEEK_HEAD)
                && !seek_heads.iter().any(|known| known.position == other.position)
            {
                seek_heads.push(other);
            }
        }
        index += 1;
    }
    let mut find = |id: u32| -> io::Result<Vec<Located>> {
        let mut found: Vec<Located> = top.iter().copied().filter(|element| element.id == id).collect();
        for &(target, relative) in &entries {
            if target == id
                && let Some(element) = located_at(&mut file, segment_data + relative)?.filter(|element| element.id == id)
                && !found.iter().any(|known| known.position == element.position)
            {
                found.push(element);
            }
        }
        Ok(found)
    };
    let old_tags = find(TAGS)?;
    let old_attachments = find(ATTACHMENTS)?;

    let mut preserved = Vec::new();
    for tags_element in &old_tags {
        let content = content_of(&mut file, tags_element)?;
        preserved.extend(children(&content).filter(|&(id, _)| id == TAG).filter_map(|(_, tag)| preserved_tag(tag)));
    }
    let new_tags = build_tags(tags, &preserved);
    let mut old_files = Vec::new();
    for attachments in &old_attachments {
        old_files.extend(attached_files(&content_of(&mut file, attachments)?));
    }
    let old_images: Vec<&Vec<u8>> = old_files.iter().filter(|(image, ..)| *image).map(|(_, data, _)| data).collect();
    let new_images: Vec<&[u8]> = tags.pictures.iter().map(|picture| picture_bytes(&picture.data)).collect();
    let pictures_changed = old_images.len() != new_images.len() || old_images.iter().zip(&new_images).any(|(old, new)| old.as_slice() != *new);
    let new_attachments = if pictures_changed { build_attachments(tags, &old_files) } else { None };

    // Titre du segment (Info/Title) et nom de la piste audio, que d'autres lecteurs
    // prennent pour le titre : mis à jour s'ils tiennent dans la place de l'ancien
    // élément, retirés sinon (l'élément raccourci est complété par un Void).
    let mut patches: Vec<(u64, Vec<u8>)> = Vec::new();
    let title = tags.title().unwrap_or("");
    for master in top.iter().filter(|element| matches!(element.id, INFO | TRACKS)) {
        let content = content_of(&mut file, master)?;
        let candidates: Vec<Vec<u8>> = if master.id == INFO {
            if !children(&content).any(|(id, _)| id == SEGMENT_TITLE) {
                continue;
            }
            let rest: Vec<u8> = children(&content).filter(|&(id, _)| id != SEGMENT_TITLE && id != VOID).flat_map(|(id, value)| element(id, value)).collect();
            vec![[rest.clone(), element(SEGMENT_TITLE, title.as_bytes())].concat(), rest]
        } else {
            let audio_named = |entry: &[u8]| children(entry).any(|(id, value)| id == TRACK_TYPE && uint(value) == 2) && children(entry).any(|(id, _)| id == TRACK_NAME);
            if !children(&content).any(|(id, entry)| id == TRACK_ENTRY && audio_named(entry)) {
                continue;
            }
            let rebuild = |with_name: bool| -> Vec<u8> {
                children(&content)
                    .filter(|&(id, _)| id != VOID)
                    .flat_map(|(id, value)| {
                        if id != TRACK_ENTRY || !audio_named(value) {
                            return element(id, value);
                        }
                        let mut entry: Vec<u8> = children(value).filter(|&(child, _)| child != TRACK_NAME).flat_map(|(child, bytes)| element(child, bytes)).collect();
                        if with_name {
                            entry.extend(element(TRACK_NAME, title.as_bytes()));
                        }
                        element(TRACK_ENTRY, &entry)
                    })
                    .collect()
            };
            vec![rebuild(true), rebuild(false)]
        };
        let size = master.size as usize;
        let fitted = candidates.into_iter().find_map(|candidate| match size.checked_sub(candidate.len())? {
            0 => Some(candidate),
            rest => void(rest).map(|filler| [candidate, filler].concat()),
        });
        if let Some(fitted) = fitted {
            let header = read_range(&mut file, master.position, master.header_len)?;
            patches.push((master.position, [header, fitted].concat()));
        }
    }

    // Sur place : un seul Tags (et Attachments si les images changent), assez de place.
    let single = |elements: &[Located]| elements.len() == 1;
    let mut in_place = !options.force_rewrite && single(&old_tags) && (!pictures_changed || single(&old_attachments) || (old_attachments.is_empty() && new_attachments.is_none()));
    if in_place {
        let room = room_after(&mut file, &old_tags[0], segment_end)?;
        match fill(new_tags.clone(), room) {
            Some(bytes) => patches.push((old_tags[0].position, bytes)),
            None => in_place = false,
        }
    }
    if in_place && pictures_changed && let Some(old) = old_attachments.first() {
        let room = room_after(&mut file, old, segment_end)?;
        let replacement = match &new_attachments {
            Some(new) => fill(new.clone(), room),
            None => void(room as usize),
        };
        match replacement {
            Some(bytes) => patches.push((old.position, bytes)),
            None => in_place = false,
        }
    }
    if in_place {
        drop(file);
        patch_in_place(path, &patches)?;
        return Ok(WriteOutcome::InPlace);
    }
    patches.retain(|(position, _)| top.iter().any(|element| matches!(element.id, INFO | TRACKS) && element.position == *position));

    // Réécriture : anciens éléments en Void, nouveaux en fin de segment.
    if seek_heads.is_empty() {
        return Err(unsupported("Matroska sans SeekHead : tags non déplaçables"));
    }
    for element in old_tags.iter().chain(if pictures_changed { old_attachments.as_slice() } else { &[] }) {
        patches.push((element.position, void(element.total() as usize).ok_or_else(|| unsupported("Élément trop petit pour un Void"))?));
    }
    // Pièces jointes d'abord : les tags, plus souvent modifiés, sont suivis du remplissage.
    let attachments_at = len - segment_data;
    let mut appended = new_attachments.clone().unwrap_or_default();
    let tags_at = attachments_at + appended.len() as u64;
    appended.extend_from_slice(&new_tags);
    appended.extend(void(options.padding.max(2)).unwrap_or_default());
    // SeekHeads reconstruits : entrées Tags (et Attachments) retirées, ajoutées au premier.
    for (index, head) in seek_heads.iter().enumerate() {
        let content = content_of(&mut file, head)?;
        let mut kept: Vec<(u32, u64)> = seek_entries(&content).into_iter().filter(|&(target, _)| target != TAGS && !(pictures_changed && target == ATTACHMENTS)).collect();
        if index == 0 {
            kept.push((TAGS, tags_at));
            if new_attachments.is_some() {
                kept.push((ATTACHMENTS, attachments_at));
            }
        }
        let room = room_after(&mut file, head, segment_end)?;
        let bytes = fill(seek_head(&kept), room).ok_or_else(|| unsupported("SeekHead Matroska sans place libre"))?;
        patches.push((head.position, bytes));
    }
    if !unknown_size {
        let width = segment.header_len - 4;
        let new_size = segment.size + appended.len() as u64;
        if new_size >= (1u64 << (7 * width)) - 1 {
            return Err(unsupported("Taille du segment Matroska trop courte"));
        }
        let mut bytes = new_size.to_be_bytes()[8 - width as usize..].to_vec();
        bytes[0] |= 0x80 >> (width - 1);
        patches.push((segment.position + 4, bytes));
    }
    drop(file);
    patches.sort_by_key(|(position, _)| *position);
    if patches.windows(2).any(|pair| pair[0].0 + pair[0].1.len() as u64 > pair[1].0) {
        return Err(unsupported("Éléments Matroska qui se chevauchent"));
    }
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        let mut position = 0u64;
        for (at, bytes) in &patches {
            copy_range(original, position, at - position, output)?;
            output.write_all(bytes)?;
            position = at + bytes.len() as u64;
        }
        copy_range(original, position, len - position, output)?;
        output.write_all(&appended)
    })?;
    Ok(WriteOutcome::Rewritten)
}
