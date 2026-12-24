//! Tag APEv2 (et APEv1) : pied de 32 octets `APETAGEX` en fin de fichier (avant un
//! éventuel ID3v1), en-tête facultatif, puis des items `taille, drapeaux, clé, valeur`.
//! Valeurs texte UTF-8 (plusieurs séparées par un octet nul), binaires (images : nom de
//! fichier puis données) ou liens externes. Les images ne sont pas chargées.

use super::super::tag_keys::text_key;
use super::super::tag_model::{Picture, PictureData, PictureKind, TagKey, Tags};
use std::io::{self, Read, Seek, SeekFrom};

pub(crate) const APE_FOOTER_LEN: usize = 32;
/// Valeurs plus grandes ignorées (hors images).
const MAX_VALUE: usize = 16 << 20;
/// Longueur lue au plus pour le nom de fichier d'une image.
const PICTURE_PREFIX: usize = 1024;

/// Pied ou en-tête APE : version, taille (items et pied, sans l'en-tête), nombre d'items,
/// drapeaux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ApeFooter {
    pub version: u32,
    pub size: u32,
    pub items: u32,
    pub flags: u32,
}

impl ApeFooter {
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < APE_FOOTER_LEN || &bytes[..8] != b"APETAGEX" {
            return None;
        }
        let u32_at = |offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let footer = Self { version: u32_at(8), size: u32_at(12), items: u32_at(16), flags: u32_at(20) };
        (footer.size as usize >= APE_FOOTER_LEN).then_some(footer)
    }

    pub(crate) fn has_header(&self) -> bool {
        self.flags & (1 << 31) != 0
    }

    /// Longueur totale, en-tête compris.
    pub(crate) fn total_len(&self) -> u64 {
        u64::from(self.size) + if self.has_header() { APE_FOOTER_LEN as u64 } else { 0 }
    }
}

/// Nom d'item APE d'une image (`Cover Art (Front)`…).
pub(crate) fn picture_kind(key: &str) -> Option<PictureKind> {
    let inner = key.strip_prefix("Cover Art (")?.strip_suffix(')')?;
    Some(match inner.to_ascii_lowercase().as_str() {
        "front" => PictureKind::FrontCover,
        "back" => PictureKind::BackCover,
        "leaflet" => PictureKind::Leaflet,
        "media" => PictureKind::Media,
        "lead artist" => PictureKind::LeadArtist,
        "artist" => PictureKind::Artist,
        "conductor" => PictureKind::Conductor,
        "band" => PictureKind::Band,
        "composer" => PictureKind::Composer,
        "lyricist" => PictureKind::Lyricist,
        "recording location" => PictureKind::RecordingLocation,
        "during recording" => PictureKind::DuringRecording,
        "during performance" => PictureKind::DuringPerformance,
        "video capture" => PictureKind::ScreenCapture,
        "fish" => PictureKind::BrightFish,
        "illustration" => PictureKind::Illustration,
        "band logotype" => PictureKind::BandLogo,
        "publisher logotype" => PictureKind::PublisherLogo,
        "png icon" => PictureKind::FileIcon,
        "icon" => PictureKind::OtherFileIcon,
        _ => PictureKind::Other,
    })
}

fn mime_of(name: &str, data: &[u8]) -> String {
    let lower = name.to_ascii_lowercase();
    if data.starts_with(&[0xFF, 0xD8]) || lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg".to_string()
    } else if data.starts_with(b"\x89PNG") || lower.ends_with(".png") {
        "image/png".to_string()
    } else if data.starts_with(b"GIF8") {
        "image/gif".to_string()
    } else {
        String::new()
    }
}

/// Item d'un tag APE en mémoire.
pub(crate) struct ApeItem<'a> {
    pub name: String,
    pub flags: u32,
    pub value: &'a [u8],
    /// Item entier (taille, drapeaux, clé, valeur).
    pub raw: &'a [u8],
}

impl ApeItem<'_> {
    pub(crate) fn is_binary(&self) -> bool {
        (self.flags >> 1) & 3 == 1
    }

    pub(crate) fn is_text(&self) -> bool {
        (self.flags >> 1) & 3 == 0
    }
}

/// Items d'un tag APE complet (en-tête facultatif, items, pied) ; `None` s'il est abîmé :
/// en-tête et pied qui divergent, item qui déborde, clé illisible, nombre d'items faux.
pub(crate) fn parse_ape_items(tag: &[u8]) -> Option<Vec<ApeItem<'_>>> {
    let footer = ApeFooter::parse(tag.get(tag.len().checked_sub(APE_FOOTER_LEN)?..)?)?;
    if !matches!(footer.version, 1000 | 2000) || footer.total_len() != tag.len() as u64 {
        return None;
    }
    let start = if footer.has_header() {
        let header = ApeFooter::parse(tag)?;
        if header.size != footer.size || header.items != footer.items || header.version != footer.version {
            return None;
        }
        APE_FOOTER_LEN
    } else {
        0
    };
    let items_end = tag.len() - APE_FOOTER_LEN;
    let mut items = Vec::new();
    let mut position = start;
    for _ in 0..footer.items {
        let head = tag.get(position..position + 8).filter(|_| position + 8 <= items_end)?;
        let len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let flags = u32::from_le_bytes(head[4..].try_into().unwrap());
        let name_len = tag[position + 8..items_end].iter().position(|&byte| byte == 0)?;
        let name = &tag[position + 8..position + 8 + name_len];
        if name.is_empty() || !name.iter().all(|byte| (0x20..=0x7E).contains(byte)) {
            return None;
        }
        let value_start = position + 9 + name_len;
        let value_end = value_start.checked_add(len).filter(|&end| end <= items_end)?;
        items.push(ApeItem { name: String::from_utf8_lossy(name).into_owned(), flags, value: &tag[value_start..value_end], raw: &tag[position..value_end] });
        position = value_end;
    }
    // Reste après le dernier item : seulement du remplissage nul.
    tag[position..items_end].iter().all(|&byte| byte == 0).then_some(items)
}

/// Lit le tag APE dont le pied (32 octets) commence à `footer_position`.
pub fn read_apev2(source: &mut (impl Read + Seek), footer_position: u64, footer: &ApeFooter) -> io::Result<Tags> {
    let items_len = u64::from(footer.size) - APE_FOOTER_LEN as u64;
    let start = footer_position.checked_sub(items_len).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Tag APE incohérent"))?;
    let mut tags = Tags::default();
    let mut position = start;
    for _ in 0..footer.items {
        // En-tête de l'item et clé (au plus 255 caractères ASCII).
        let mut head = [0u8; 8 + 256];
        let available = (footer_position - position).min(head.len() as u64) as usize;
        if available < 9 {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        source.read_exact(&mut head[..available])?;
        let value_len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let flags = u32::from_le_bytes(head[4..8].try_into().unwrap());
        let Some(key_len) = head[8..available].iter().position(|&byte| byte == 0) else { break };
        let key = String::from_utf8_lossy(&head[8..8 + key_len]).into_owned();
        let value_position = position + 9 + key_len as u64;
        if value_position + value_len as u64 > footer_position {
            break;
        }
        position = value_position + value_len as u64;
        let binary = (flags >> 1) & 3 == 1;
        if binary {
            let Some(kind) = picture_kind(&key) else { continue };
            let mut prefix = vec![0u8; value_len.min(PICTURE_PREFIX)];
            source.seek(SeekFrom::Start(value_position))?;
            source.read_exact(&mut prefix)?;
            let name_len = prefix.iter().position(|&byte| byte == 0).unwrap_or(0);
            let name = String::from_utf8_lossy(&prefix[..name_len]).into_owned();
            let image_offset = value_position + name_len as u64 + 1;
            tags.pictures.push(Picture {
                kind,
                mime: mime_of(&name, prefix.get(name_len + 1..).unwrap_or(&[])),
                description: name,
                data: PictureData::Deferred { offset: image_offset, len: (value_len - (name_len + 1).min(value_len)) as u64 },
            });
            continue;
        }
        if value_len > MAX_VALUE {
            continue;
        }
        let mut value = vec![0u8; value_len];
        source.seek(SeekFrom::Start(value_position))?;
        source.read_exact(&mut value)?;
        add_text(&mut tags, text_key(&key), &value);
    }
    Ok(tags)
}

fn add_text(tags: &mut Tags, key: TagKey, value: &[u8]) {
    for part in value.split(|&byte| byte == 0) {
        // UTF-8 invalide (APEv1, vieux logiciels) : octets gardés un à un, en Latin-1.
        let text = std::str::from_utf8(part).map_or_else(|_| part.iter().map(|&byte| char::from(byte)).collect(), str::to_string);
        let text = text.trim_end_matches('\0');
        if text.is_empty() {
            continue;
        }
        match key {
            TagKey::TrackNumber | TagKey::DiscNumber => {
                let total = if key == TagKey::TrackNumber { TagKey::TrackTotal } else { TagKey::DiscTotal };
                match text.split_once('/') {
                    Some((number, count)) => {
                        tags.add(key.clone(), number.trim());
                        if !count.trim().is_empty() {
                            tags.add(total, count.trim());
                        }
                    }
                    None => tags.add(key.clone(), text.trim()),
                }
            }
            _ => tags.add(key.clone(), text),
        }
    }
}
