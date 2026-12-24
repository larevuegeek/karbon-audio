//! Tags iTunes des fichiers MP4 (`moov/udta/meta/ilst`, ou `moov/meta/ilst`). Seuls les
//! en-têtes des boxes sont lus pour descendre jusqu'à `ilst` : les tables d'échantillons de
//! `moov` et `mdat` sont sautées. Les pochettes (`covr`) restent dans le fichier.
//!
//! Chaque atome de l'`ilst` contient une ou plusieurs boxes `data` : type (1 UTF-8, 2 UTF-16,
//! 13 JPEG, 14 PNG, 21 entier signé, 22 non signé, 0 binaire), langue, puis la valeur.

use crate::tags::tag_keys::{ID3V1_GENRES, mp4_freeform_key, mp4_item_key};
use crate::tags::chapters::{Chapter, with_following_ends};
use crate::tags::tag_model::{Picture, PictureData, PictureKind, TagKey, Tags};
use std::io::{self, Read, Seek, SeekFrom};

/// Atome d'`ilst` plus grand ignoré (hors pochettes).
const MAX_ITEM: u64 = 16 << 20;

#[derive(Clone, Copy)]
struct BoxHeader {
    kind: [u8; 4],
    /// Position du contenu.
    content: u64,
    end: u64,
}

/// En-tête de la box en `position`, bornée par `parent_end`.
fn box_header(source: &mut (impl Read + Seek), position: u64, parent_end: u64) -> io::Result<Option<BoxHeader>> {
    if position.saturating_add(8) > parent_end {
        return Ok(None);
    }
    let mut header = [0u8; 8];
    source.seek(SeekFrom::Start(position))?;
    source.read_exact(&mut header)?;
    let kind: [u8; 4] = header[4..].try_into().unwrap();
    let (size, header_len) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
        0 => (parent_end - position, 8),
        1 => {
            let mut extended = [0u8; 8];
            source.read_exact(&mut extended)?;
            (u64::from_be_bytes(extended), 16)
        }
        size => (u64::from(size), 8),
    };
    if size < header_len || position.saturating_add(size) > parent_end {
        return Ok(None);
    }
    Ok(Some(BoxHeader { kind, content: position + header_len, end: position + size }))
}

/// Premier enfant du type demandé entre `start` et `end`.
fn find_child(source: &mut (impl Read + Seek), start: u64, end: u64, kind: &[u8; 4]) -> io::Result<Option<BoxHeader>> {
    let mut position = start;
    while let Some(header) = box_header(source, position, end)? {
        if &header.kind == kind {
            return Ok(Some(header));
        }
        position = header.end;
    }
    Ok(None)
}

/// `meta` est une FullBox en MP4, une simple box dans les fichiers QuickTime.
fn meta_children(source: &mut (impl Read + Seek), meta: BoxHeader) -> io::Result<u64> {
    let mut probe = [0u8; 8];
    source.seek(SeekFrom::Start(meta.content))?;
    if meta.content + 8 <= meta.end && source.read_exact(&mut probe).is_ok() && &probe[4..] == b"hdlr" {
        return Ok(meta.content);
    }
    Ok(meta.content + 4)
}

pub(crate) fn read_mp4_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let mut tags = Tags::default();
    let Some(moov) = find_child(source, start, file_len, b"moov")? else { return Ok(tags) };
    let mut ilst = None;
    if let Some(udta) = find_child(source, moov.content, moov.end, b"udta")?
        && let Some(meta) = find_child(source, udta.content, udta.end, b"meta")?
    {
        let start = meta_children(source, meta)?;
        ilst = find_child(source, start, meta.end, b"ilst")?;
    }
    if ilst.is_none()
        && let Some(meta) = find_child(source, moov.content, moov.end, b"meta")?
    {
        let start = meta_children(source, meta)?;
        ilst = find_child(source, start, meta.end, b"ilst")?;
    }
    let Some(ilst) = ilst else { return Ok(tags) };
    let mut position = ilst.content;
    while let Some(item) = box_header(source, position, ilst.end)? {
        position = item.end;
        if &item.kind == b"covr" {
            read_covers(source, item, &mut tags)?;
        } else if item.end - item.content <= MAX_ITEM {
            let mut payload = vec![0u8; (item.end - item.content) as usize];
            source.seek(SeekFrom::Start(item.content))?;
            source.read_exact(&mut payload)?;
            parse_item(&item.kind, &payload, &mut tags);
        }
    }
    Ok(tags)
}

/// Images : une box `data` par image, notée sans être lue.
fn read_covers(source: &mut (impl Read + Seek), item: BoxHeader, tags: &mut Tags) -> io::Result<()> {
    let mut position = item.content;
    while let Some(data) = box_header(source, position, item.end)? {
        position = data.end;
        if &data.kind != b"data" || data.end - data.content < 8 {
            continue;
        }
        let mut head = [0u8; 4];
        source.seek(SeekFrom::Start(data.content))?;
        source.read_exact(&mut head)?;
        let mime = match u32::from_be_bytes(head) & 0x00FF_FFFF {
            13 => "image/jpeg",
            14 => "image/png",
            27 => "image/bmp",
            _ => "",
        };
        // `covr` ne dit pas le type : la première image est la pochette avant.
        let kind = if tags.pictures.is_empty() { PictureKind::FrontCover } else { PictureKind::Other };
        tags.pictures.push(Picture {
            kind,
            mime: mime.to_string(),
            description: String::new(),
            data: PictureData::Deferred { offset: data.content + 8, len: data.end - data.content - 8 },
        });
    }
    Ok(())
}

/// Boxes enfants d'un contenu en mémoire : (type, contenu).
pub(super) fn children(mut bytes: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(bytes.get(..4)?.try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes.get(4..8)?.try_into().unwrap();
        if size < 8 || size > bytes.len() {
            return None;
        }
        let (current, rest) = bytes.split_at(size);
        bytes = rest;
        Some((kind, &current[8..]))
    })
}

fn be_int(bytes: &[u8], signed: bool) -> Option<i64> {
    let value = match bytes.len() {
        1 if signed => i64::from(bytes[0] as i8),
        1 => i64::from(bytes[0]),
        2 if signed => i64::from(i16::from_be_bytes(bytes.try_into().unwrap())),
        2 => i64::from(u16::from_be_bytes(bytes.try_into().unwrap())),
        3 => i64::from(u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]])),
        4 if signed => i64::from(i32::from_be_bytes(bytes.try_into().unwrap())),
        4 => i64::from(u32::from_be_bytes(bytes.try_into().unwrap())),
        8 => i64::from_be_bytes(bytes.try_into().unwrap()),
        _ => return None,
    };
    Some(value)
}

pub(super) fn text(kind: u32, value: &[u8]) -> Option<String> {
    match kind {
        1 => Some(String::from_utf8_lossy(value).into_owned()),
        2 => {
            let units = value.as_chunks::<2>().0.iter().map(|&pair| u16::from_be_bytes(pair));
            Some(char::decode_utf16(units).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
        }
        21 => be_int(value, true).map(|number| number.to_string()),
        0 | 22 => be_int(value, false).map(|number| number.to_string()),
        _ => None,
    }
}

/// Chapitres Nero (`moov/udta/chpl`) : début en centaines de nanosecondes et titre UTF-8 ;
/// la fin d'un chapitre est le début du suivant.
pub(crate) fn read_mp4_chapters(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Vec<Chapter>> {
    let Some(moov) = find_child(source, start, file_len, b"moov")? else { return Ok(Vec::new()) };
    let Some(udta) = find_child(source, moov.content, moov.end, b"udta")? else { return Ok(Vec::new()) };
    let Some(chpl) = find_child(source, udta.content, udta.end, b"chpl")? else { return Ok(Vec::new()) };
    if chpl.end - chpl.content > MAX_ITEM {
        return Ok(Vec::new());
    }
    let mut payload = vec![0u8; (chpl.end - chpl.content) as usize];
    source.seek(SeekFrom::Start(chpl.content))?;
    source.read_exact(&mut payload)?;
    Ok(with_following_ends(parse_chpl(&payload)))
}

/// Version et drapeaux, 4 octets réservés en version 1 (comme le lit FFmpeg), nombre de
/// chapitres, puis pour chacun début sur 64 bits, longueur du titre et titre.
fn parse_chpl(payload: &[u8]) -> Vec<Chapter> {
    let mut chapters = Vec::new();
    let Some(&version) = payload.first() else { return chapters };
    let mut position = if version == 0 { 4 } else { 8 };
    let Some(&count) = payload.get(position) else { return chapters };
    position += 1;
    for _ in 0..count {
        let Some(head) = payload.get(position..position + 9) else { break };
        let start = u64::from_be_bytes(head[..8].try_into().unwrap());
        let title_len = usize::from(head[8]);
        let Some(title) = payload.get(position + 9..position + 9 + title_len) else { break };
        position += 9 + title_len;
        let title = String::from_utf8_lossy(title).trim().to_string();
        chapters.push(Chapter { start_seconds: start as f64 / 10_000_000.0, end_seconds: None, title: (!title.is_empty()).then_some(title), url: None });
    }
    chapters
}

/// Un atome de l'`ilst` (hors pochettes).
fn parse_item(atom: &[u8; 4], payload: &[u8], tags: &mut Tags) {
    let mut freeform_name = None;
    for (kind, content) in children(payload) {
        match &kind {
            b"name" => freeform_name = content.get(4..).map(|name| String::from_utf8_lossy(name).into_owned()),
            b"data" if content.len() >= 8 => {
                let data_type = u32::from_be_bytes(content[..4].try_into().unwrap()) & 0x00FF_FFFF;
                let value = &content[8..];
                match atom {
                    b"trkn" | b"disk" => {
                        let (number_key, total_key) = if atom == b"trkn" { (TagKey::TrackNumber, TagKey::TrackTotal) } else { (TagKey::DiscNumber, TagKey::DiscTotal) };
                        let field = |at: usize| value.get(at..at + 2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).filter(|&number| number > 0);
                        if let Some(number) = field(2) {
                            tags.add(number_key, number.to_string());
                        }
                        if let Some(total) = field(4) {
                            tags.add(total_key, total.to_string());
                        }
                    }
                    b"gnre" => {
                        let genre = be_int(value, false).and_then(|index| ID3V1_GENRES.get(usize::try_from(index).ok()?.checked_sub(1)?));
                        if let Some(genre) = genre {
                            tags.add(TagKey::Genre, *genre);
                        }
                    }
                    b"----" => {
                        if let (Some(name), Some(value)) = (&freeform_name, text(data_type, value)) {
                            tags.add(mp4_freeform_key(name), value);
                        }
                    }
                    _ => {
                        // iTunes écrit `tmpo` et `cpil` à 0 par défaut : valeur absente.
                        let default_zero = matches!(atom, b"tmpo" | b"cpil") && value.iter().all(|&byte| byte == 0);
                        if let Some(value) = text(data_type, value).filter(|value| !value.is_empty() && !default_zero) {
                            tags.add(mp4_item_key(atom), value);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
