//! Tags ASF (WMA) dans l'objet d'en-tête : description du contenu (titre, auteur, copyright,
//! description), description étendue (attributs `WM/…`), et dans l'extension d'en-tête les
//! objets Metadata et Metadata Library (attributs plus grands, souvent les pochettes).
//!
//! Attribut : nom UTF-16LE, type (0 chaîne UTF-16LE, 1 octets, 2 booléen, 3 u32, 4 u64,
//! 5 u16, 6 GUID) et valeur. `WM/Picture` : type d'image, taille, MIME et description
//! terminés par un zéro, puis l'image, laissée dans le fichier.

use crate::source::format::asf::{CONTENT_DESCRIPTION, EXTENDED_CONTENT_DESCRIPTION, HEADER_EXTENSION, HEADER_OBJECT, METADATA, METADATA_LIBRARY};
use crate::tags::tag_keys::asf_attribute_key;
use crate::tags::tag_model::{Picture, PictureData, PictureKind, TagKey, Tags};
use std::io::{self, Read, Seek, SeekFrom};

/// Valeur d'attribut plus grande ignorée (hors pochettes).
const MAX_VALUE: usize = 1 << 20;
/// Longueur lue au plus pour l'en-tête d'une pochette.
const PICTURE_PREFIX: usize = 4096;

fn read_vec(source: &mut (impl Read + Seek), position: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    source.seek(SeekFrom::Start(position))?;
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn utf16(bytes: &[u8]) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair));
    let text: String = char::decode_utf16(units).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
    text.trim_end_matches('\0').to_string()
}

/// Valeur textuelle d'un attribut ; `None` pour les octets et les GUID.
pub(super) fn value_text(kind: u16, value: &[u8]) -> Option<String> {
    let int = |len: usize| -> Option<u64> {
        let bytes = value.get(..len)?;
        Some(bytes.iter().rev().fold(0u64, |acc, &byte| (acc << 8) | u64::from(byte)))
    };
    match kind {
        0 => Some(utf16(value)),
        2 => Some(u8::from(value.iter().any(|&byte| byte != 0)).to_string()),
        3 => int(4).map(|number| number.to_string()),
        4 => int(8).map(|number| number.to_string()),
        5 => int(2).map(|number| number.to_string()),
        _ => None,
    }
}

/// Attributs rassemblés : les objets se répètent parfois, les doublons sont écartés.
#[derive(Default)]
struct Attributes {
    tags: Tags,
    /// `WM/Track` : numéro de piste à partir de 0, si `WM/TrackNumber` manque.
    zero_based_track: Option<u64>,
}

impl Attributes {
    fn add(&mut self, key: TagKey, value: String) {
        let value = value.trim().to_string();
        if value.is_empty() || self.tags.get_all(&key).contains(&value) {
            return;
        }
        let total = match key {
            TagKey::TrackNumber => Some(TagKey::TrackTotal),
            TagKey::DiscNumber => Some(TagKey::DiscTotal),
            _ => None,
        };
        if let (Some(total), Some((number, count))) = (total, value.split_once('/')) {
            self.add(key, number.to_string());
            if self.tags.get(&total).is_none() {
                self.add(total, count.to_string());
            }
            return;
        }
        self.tags.add(key, value);
    }

    /// Attribut nommé ; `value_position` : position de la valeur dans le fichier.
    fn attribute(&mut self, source: &mut (impl Read + Seek), name: &str, kind: u16, value_position: u64, value_len: usize) -> io::Result<()> {
        if name.eq_ignore_ascii_case("WM/Picture") {
            if kind == 1 {
                let prefix = read_vec(source, value_position, value_len.min(PICTURE_PREFIX))?;
                self.tags.pictures.extend(parse_picture(&prefix, value_position, value_len));
            }
            return Ok(());
        }
        if value_len > MAX_VALUE {
            return Ok(());
        }
        let value = read_vec(source, value_position, value_len)?;
        let Some(text) = value_text(kind, &value) else { return Ok(()) };
        if name.eq_ignore_ascii_case("WM/Track") {
            self.zero_based_track = text.trim().parse().ok();
            return Ok(());
        }
        self.add(asf_attribute_key(name), text);
        Ok(())
    }
}

/// En-tête d'une pochette `WM/Picture` ; l'image reste dans le fichier.
fn parse_picture(prefix: &[u8], value_position: u64, value_len: usize) -> Option<Picture> {
    let kind = PictureKind::from_code(u32::from(*prefix.first()?));
    let data_len = u32::from_le_bytes(prefix.get(1..5)?.try_into().ok()?) as usize;
    let mut position = 5;
    let mut string = || -> Option<String> {
        let rest = prefix.get(position..)?;
        let end = rest.as_chunks::<2>().0.iter().position(|pair| *pair == [0, 0])? * 2;
        position += end + 2;
        Some(utf16(&rest[..end]))
    };
    let mime = string()?;
    let description = string()?;
    let len = data_len.min(value_len.checked_sub(position)?);
    Some(Picture {
        kind,
        mime,
        description,
        data: PictureData::Deferred { offset: value_position + position as u64, len: len as u64 },
    })
}

/// Objets enfants entre `start` et `end` : (GUID, contenu, fin).
fn objects(source: &mut (impl Read + Seek), start: u64, end: u64) -> io::Result<Vec<([u8; 16], u64, u64)>> {
    let mut found = Vec::new();
    let mut position = start;
    while position + 24 <= end {
        let header = read_vec(source, position, 24)?;
        let size = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let Some(object_end) = position.checked_add(size).filter(|&object_end| size >= 24 && object_end <= end) else { break };
        found.push((header[..16].try_into().unwrap(), position + 24, object_end));
        position = object_end;
    }
    Ok(found)
}

pub(crate) fn read_asf_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let mut attributes = Attributes::default();
    if start + 30 > file_len {
        return Ok(attributes.tags);
    }
    let header = read_vec(source, start, 30)?;
    if header[..16] != HEADER_OBJECT {
        return Ok(attributes.tags);
    }
    let header_end = start.saturating_add(u64::from_le_bytes(header[16..24].try_into().unwrap())).min(file_len);
    for (guid, content, end) in objects(source, start + 30, header_end)? {
        if guid == CONTENT_DESCRIPTION {
            read_content_description(source, content, end, &mut attributes)?;
        } else if guid == EXTENDED_CONTENT_DESCRIPTION {
            read_extended_content(source, content, end, &mut attributes)?;
        } else if guid == HEADER_EXTENSION && content + 22 <= end {
            for (guid, content, end) in objects(source, content + 22, end)? {
                if guid == METADATA || guid == METADATA_LIBRARY {
                    read_metadata_records(source, content, end, &mut attributes)?;
                }
            }
        }
    }
    let mut tags = attributes.tags;
    if tags.get(&TagKey::TrackNumber).is_none()
        && let Some(track) = attributes.zero_based_track
    {
        tags.add(TagKey::TrackNumber, (track + 1).to_string());
    }
    Ok(tags)
}

/// Titre, auteur, copyright, description et classement, de longueurs données en tête.
fn read_content_description(source: &mut (impl Read + Seek), content: u64, end: u64, attributes: &mut Attributes) -> io::Result<()> {
    let len = (end - content) as usize;
    if !(10..=MAX_VALUE).contains(&len) {
        return Ok(());
    }
    let bytes = read_vec(source, content, len)?;
    let mut position = 10;
    for (index, name) in ["Title", "Author", "Copyright", "Description"].iter().enumerate() {
        let field_len = usize::from(u16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]));
        let Some(field) = bytes.get(position..position + field_len) else { break };
        position += field_len;
        attributes.add(asf_attribute_key(name), utf16(field));
    }
    Ok(())
}

/// Description étendue : nombre d'attributs, puis nom, type et valeur de chacun.
fn read_extended_content(source: &mut (impl Read + Seek), content: u64, end: u64, attributes: &mut Attributes) -> io::Result<()> {
    if content + 2 > end {
        return Ok(());
    }
    let count = u16::from_le_bytes(read_vec(source, content, 2)?.try_into().unwrap());
    let mut position = content + 2;
    for _ in 0..count {
        if position + 2 > end {
            break;
        }
        let name_len = u64::from(u16::from_le_bytes(read_vec(source, position, 2)?.try_into().unwrap()));
        if position + 2 + name_len + 4 > end {
            break;
        }
        let name = utf16(&read_vec(source, position + 2, name_len as usize)?);
        let fields = read_vec(source, position + 2 + name_len, 4)?;
        let kind = u16::from_le_bytes([fields[0], fields[1]]);
        let value_len = u64::from(u16::from_le_bytes([fields[2], fields[3]]));
        let value_position = position + 2 + name_len + 4;
        if value_position + value_len > end {
            break;
        }
        attributes.attribute(source, &name, kind, value_position, value_len as usize)?;
        position = value_position + value_len;
    }
    Ok(())
}

/// Metadata et Metadata Library : langue ou réservé, flux, longueur du nom, type, longueur
/// de la valeur sur 32 bits, puis nom et valeur. Les booléens y tiennent sur 16 bits. Les
/// enregistrements propres à un flux ou à une langue ne décrivent pas le morceau : ignorés.
fn read_metadata_records(source: &mut (impl Read + Seek), content: u64, end: u64, attributes: &mut Attributes) -> io::Result<()> {
    if content + 2 > end {
        return Ok(());
    }
    let count = u16::from_le_bytes(read_vec(source, content, 2)?.try_into().unwrap());
    let mut position = content + 2;
    for _ in 0..count {
        if position + 12 > end {
            break;
        }
        let fields = read_vec(source, position, 12)?;
        let name_len = u64::from(u16::from_le_bytes([fields[4], fields[5]]));
        let kind = u16::from_le_bytes([fields[6], fields[7]]);
        let value_len = u64::from(u32::from_le_bytes(fields[8..12].try_into().unwrap()));
        let name_position = position + 12;
        let value_position = name_position + name_len;
        if value_position + value_len > end {
            break;
        }
        let (language, stream) = (u16::from_le_bytes([fields[0], fields[1]]), u16::from_le_bytes([fields[2], fields[3]]));
        if language == 0 && stream == 0 {
            let name = utf16(&read_vec(source, name_position, name_len as usize)?);
            attributes.attribute(source, &name, kind, value_position, value_len as usize)?;
        }
        position = value_position + value_len;
    }
    Ok(())
}
