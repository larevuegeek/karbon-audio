//! Tags Matroska et WebM. Le segment est parcouru par en-têtes jusqu'au premier cluster ;
//! `Tags` et `Attachments`, souvent placés en fin de fichier, sont retrouvés par le SeekHead.
//!
//! Chaque `Tag` peut viser un niveau (`TargetTypeValue` ou `TargetType`) : 30 pour la piste,
//! 50 pour l'album. `TITLE` et `ARTIST` d'album deviennent album et artiste de l'album,
//! `PART_NUMBER` est le numéro de piste (30) ou de disque (50), `TOTAL_PARTS` le nombre de
//! pistes (50) ou de disques (60 et plus). Sans niveau explicite (FFmpeg, tags d'un flux),
//! les noms sont lus à plat, comme des champs de piste — la spécification dit 50, mais les
//! fichiers audio courants l'entendent ainsi. Les champs de piste l'emportent ; le titre du
//! segment (`Info/Title`), puis le nom de la piste audio, servent de titre à défaut. Les pièces jointes image sont les pochettes.
//! Les statistiques de mkvmerge (`DURATION`, `BPS`, `NUMBER_OF_FRAMES`…) sont écartées.

use crate::source::format::matroska::ebml::{UNKNOWN_SIZE, children, read_header, string, uint};
use crate::tags::tag_keys::matroska_tag_key;
use crate::tags::tag_model::{Picture, PictureData, PictureKind, TagKey, Tags};
use std::io::{self, Read, Seek, SeekFrom};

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
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;
const ATTACHMENTS: u32 = 0x1941_A469;
const ATTACHED_FILE: u32 = 0x61A7;
const FILE_DESCRIPTION: u32 = 0x467E;
const FILE_NAME: u32 = 0x466E;
const FILE_MIME_TYPE: u32 = 0x4660;
const FILE_DATA: u32 = 0x465C;

/// Éléments de premier niveau parcourus au plus avant le premier cluster.
const MAX_TOP_LEVEL: usize = 256;
/// Éléments `Tags` et `Info` plus grands ignorés.
const MAX_ELEMENT: u64 = 16 << 20;

fn read_content(source: &mut (impl Read + Seek), position: u64, size: u64) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; size as usize];
    source.seek(SeekFrom::Start(position))?;
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Élément à `position` : (identifiant, contenu, taille).
fn element_at(source: &mut (impl Read + Seek), position: u64) -> io::Result<Option<(u32, u64, u64)>> {
    source.seek(SeekFrom::Start(position))?;
    Ok(match read_header(source) {
        Ok(Some((id, size, header_len))) => Some((id, position + header_len, size)),
        _ => None,
    })
}

pub(crate) fn read_matroska_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let Some((EBML, content, size)) = element_at(source, start)? else { return Ok(Tags::default()) };
    let Some((SEGMENT, segment_data, size)) = element_at(source, content + size)? else { return Ok(Tags::default()) };
    let end = if size == UNKNOWN_SIZE { file_len } else { segment_data.saturating_add(size).min(file_len) };

    let (mut tags_at, mut attachments_at, mut title, mut track_name) = (Vec::new(), Vec::new(), None, None);
    let mut position = segment_data;
    for _ in 0..MAX_TOP_LEVEL {
        let Some((id, content, size)) = element_at(source, position)?.filter(|_| position < end) else { break };
        if id == CLUSTER || size == UNKNOWN_SIZE {
            break;
        }
        match id {
            SEEK_HEAD if size <= MAX_ELEMENT => {
                for (element, seek) in children(&read_content(source, content, size)?) {
                    if element != SEEK {
                        continue;
                    }
                    let (mut target, mut at) = (0, None);
                    for (element, value) in children(seek) {
                        match element {
                            SEEK_ID => target = uint(value) as u32,
                            SEEK_POSITION => at = Some(segment_data.saturating_add(uint(value))),
                            _ => {}
                        }
                    }
                    match (target, at) {
                        (TAGS, Some(at)) => tags_at.push(at),
                        (ATTACHMENTS, Some(at)) => attachments_at.push(at),
                        _ => {}
                    }
                }
            }
            INFO if size <= MAX_ELEMENT => {
                let info = read_content(source, content, size)?;
                title = children(&info).find(|&(element, _)| element == SEGMENT_TITLE).map(|(_, value)| string(value));
            }
            TRACKS if size <= MAX_ELEMENT && track_name.is_none() => {
                let tracks = read_content(source, content, size)?;
                track_name = children(&tracks).filter(|&(element, _)| element == TRACK_ENTRY).find_map(|(_, entry)| {
                    let audio = children(entry).any(|(element, value)| element == TRACK_TYPE && uint(value) == 2);
                    let name = children(entry).find(|&(element, _)| element == TRACK_NAME).map(|(_, value)| string(value));
                    name.filter(|_| audio)
                });
            }
            TAGS => tags_at.push(position),
            ATTACHMENTS => attachments_at.push(position),
            _ => {}
        }
        position = content.saturating_add(size);
    }
    tags_at.sort_unstable();
    tags_at.dedup();
    attachments_at.sort_unstable();
    attachments_at.dedup();

    let (mut track, mut album) = (Tags::default(), Tags::default());
    for at in tags_at {
        if let Some((TAGS, content, size)) = element_at(source, at)?
            && size <= MAX_ELEMENT
            && content + size <= file_len
        {
            for (element, tag) in children(&read_content(source, content, size)?) {
                if element == TAG {
                    read_tag(tag, &mut track, &mut album);
                }
            }
        }
    }
    let mut tags = track;
    tags.merge_missing(album);
    if tags.get(&TagKey::Title).is_none()
        && let Some(title) = [title, track_name].into_iter().flatten().find(|title| !title.trim().is_empty())
    {
        tags.add(TagKey::Title, title);
    }
    if tags.get(&TagKey::Artist).is_none() {
        let artists = tags.get_all(&TagKey::AlbumArtist).to_vec();
        tags.set_all(TagKey::Artist, artists);
    }
    for at in attachments_at {
        if let Some((ATTACHMENTS, content, size)) = element_at(source, at)?
            && size != UNKNOWN_SIZE
        {
            read_attachments(source, content, content.saturating_add(size).min(file_len), &mut tags)?;
        }
    }
    Ok(tags)
}

/// Un `Tag` : niveau visé, puis ses `SimpleTag` (éventuellement imbriqués).
fn read_tag(tag: &[u8], track: &mut Tags, album: &mut Tags) {
    let targets = children(tag).find(|&(element, _)| element == TARGETS).map_or(&[][..], |(_, targets)| targets);
    let mut level = 30;
    for (element, value) in children(targets) {
        match element {
            TARGET_TYPE_VALUE => level = uint(value),
            TARGET_TYPE => {
                level = match string(value).to_ascii_uppercase().as_str() {
                    "COLLECTION" => 70,
                    "EDITION" | "ISSUE" | "VOLUME" | "OPUS" | "SEASON" | "SEQUEL" => 60,
                    "ALBUM" | "OPERA" | "CONCERT" | "MOVIE" | "EPISODE" => 50,
                    "PART" | "SESSION" => 40,
                    "SUBTRACK" | "MOVEMENT" | "SCENE" => 20,
                    "SHOT" => 10,
                    _ => 30,
                }
            }
            _ => {}
        }
    }
    let target = if level >= 50 { album } else { track };
    for (element, simple) in children(tag) {
        if element == SIMPLE_TAG {
            read_simple_tag(simple, level, None, target);
        }
    }
}

/// `SimpleTag` : nom, valeur, et enfants (`SORT_WITH` donne le tri du parent).
fn read_simple_tag(simple: &[u8], level: u64, parent: Option<&TagKey>, tags: &mut Tags) {
    let (mut name, mut value) = (None, None);
    for (element, content) in children(simple) {
        match element {
            TAG_NAME => name = Some(string(content)),
            TAG_STRING => value = Some(string(content)),
            _ => {}
        }
    }
    let Some(name) = name else { return };
    let key = match (name.eq_ignore_ascii_case("SORT_WITH"), parent) {
        (true, Some(parent)) => sort_key(parent),
        _ => matroska_tag_key(&name, level),
    };
    if let (Some(key), Some(value)) = (&key, value.as_deref().map(str::trim).filter(|value| !value.is_empty())) {
        let total = match key {
            TagKey::TrackNumber => Some(TagKey::TrackTotal),
            TagKey::DiscNumber => Some(TagKey::DiscTotal),
            _ => None,
        };
        match (total, value.split_once('/')) {
            (Some(total), Some((number, count))) => {
                tags.add(key.clone(), number.trim());
                if !count.trim().is_empty() {
                    tags.add(total, count.trim());
                }
            }
            _ => tags.add(key.clone(), value),
        }
    }
    for (element, child) in children(simple) {
        if element == SIMPLE_TAG {
            read_simple_tag(child, level, key.as_ref(), tags);
        }
    }
}

fn sort_key(key: &TagKey) -> Option<TagKey> {
    match key {
        TagKey::Title => Some(TagKey::TitleSort),
        TagKey::Artist => Some(TagKey::ArtistSort),
        TagKey::Album => Some(TagKey::AlbumSort),
        TagKey::AlbumArtist => Some(TagKey::AlbumArtistSort),
        TagKey::Composer => Some(TagKey::ComposerSort),
        _ => None,
    }
}

/// Pièces jointes : les images deviennent des pochettes, laissées dans le fichier.
fn read_attachments(source: &mut (impl Read + Seek), start: u64, end: u64, tags: &mut Tags) -> io::Result<()> {
    let mut position = start;
    while position < end {
        let Some((id, content, size)) = element_at(source, position)? else { break };
        if size == UNKNOWN_SIZE || content.saturating_add(size) > end {
            break;
        }
        position = content + size;
        if id != ATTACHED_FILE {
            continue;
        }
        let (mut name, mut mime, mut description, mut data) = (String::new(), String::new(), String::new(), None);
        let mut child = content;
        while child < content + size {
            let Some((id, child_content, child_size)) = element_at(source, child)? else { break };
            if child_size == UNKNOWN_SIZE || child_content.saturating_add(child_size) > content + size {
                break;
            }
            match id {
                FILE_NAME | FILE_MIME_TYPE | FILE_DESCRIPTION if child_size <= 4096 => {
                    let text = string(&read_content(source, child_content, child_size)?);
                    match id {
                        FILE_NAME => name = text,
                        FILE_MIME_TYPE => mime = text,
                        _ => description = text,
                    }
                }
                FILE_DATA => data = Some((child_content, child_size)),
                _ => {}
            }
            child = child_content + child_size;
        }
        if let Some((offset, len)) = data
            && mime.starts_with("image/")
        {
            let lower = name.to_ascii_lowercase();
            let kind = if lower.starts_with("cover") || lower.starts_with("front") { PictureKind::FrontCover } else { PictureKind::Other };
            tags.pictures.push(Picture { kind, mime, description, data: PictureData::Deferred { offset, len } });
        }
    }
    Ok(())
}
