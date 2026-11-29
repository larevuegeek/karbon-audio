//! Écriture d'un tag APEv2 : en-tête, items, pied. Noms usuels (`Title`, `Artist`,
//! `Album Artist`, `Year`, `Track` « 3/12 »…), sinon le nom canonique ; valeurs multiples
//! séparées par un octet nul ; images en items binaires `Cover Art (…)` (nom de fichier,
//! zéro, données). Les items binaires qui ne sont pas des images sont recopiés depuis
//! l'ancien tag.

use super::apev2_reader::{APE_FOOTER_LEN, ApeFooter};
use crate::tags::tag_model::{PictureKind, TagKey, Tags};
use crate::tags::write::picture_bytes;

/// Drapeaux : tag avec en-tête, item binaire, bloc d'en-tête.
const HAS_HEADER: u32 = 1 << 31;
const IS_HEADER: u32 = 1 << 29;
const BINARY: u32 = 1 << 1;

fn item_name(key: &TagKey) -> String {
    let name = match key {
        TagKey::Title => "Title",
        TagKey::Artist => "Artist",
        TagKey::Album => "Album",
        TagKey::AlbumArtist => "Album Artist",
        TagKey::Date => "Year",
        TagKey::TrackNumber => "Track",
        TagKey::DiscNumber => "Disc",
        TagKey::Genre => "Genre",
        TagKey::Comment => "Comment",
        TagKey::Composer => "Composer",
        TagKey::Native(name) => name,
        other => other.name(),
    };
    name.to_string()
}

/// Clé valide : 2 à 255 caractères ASCII imprimables, hors noms réservés.
fn valid_name(name: &str) -> bool {
    (2..=255).contains(&name.len())
        && name.bytes().all(|byte| (0x20..=0x7E).contains(&byte))
        && !["ID3", "TAG", "OggS", "MP+"].iter().any(|reserved| name.eq_ignore_ascii_case(reserved))
}

fn picture_name(kind: PictureKind) -> &'static str {
    match kind {
        PictureKind::FrontCover => "Front",
        PictureKind::BackCover => "Back",
        PictureKind::Leaflet => "Leaflet",
        PictureKind::Media => "Media",
        PictureKind::LeadArtist => "Lead Artist",
        PictureKind::Artist => "Artist",
        PictureKind::Conductor => "Conductor",
        PictureKind::Band => "Band",
        PictureKind::Composer => "Composer",
        PictureKind::Lyricist => "Lyricist",
        PictureKind::RecordingLocation => "Recording Location",
        PictureKind::DuringRecording => "During Recording",
        PictureKind::DuringPerformance => "During Performance",
        PictureKind::ScreenCapture => "Video Capture",
        PictureKind::BrightFish => "Fish",
        PictureKind::Illustration => "Illustration",
        PictureKind::BandLogo => "Band Logotype",
        PictureKind::PublisherLogo => "Publisher Logotype",
        PictureKind::FileIcon => "PNG Icon",
        PictureKind::OtherFileIcon => "Icon",
        PictureKind::Other => "Other",
    }
}

fn item(name: &str, flags: u32, value: &[u8]) -> Vec<u8> {
    let mut out = (value.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(value);
    out
}

/// Items binaires de l'ancien tag (`old` : tag complet) qui ne sont pas des images.
fn preserved_items(old: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut items = Vec::new();
    let Some(footer) = old.len().checked_sub(APE_FOOTER_LEN).and_then(|at| ApeFooter::parse(&old[at..])) else { return items };
    let items_end = old.len() - APE_FOOTER_LEN;
    let mut position = items_end.saturating_sub(footer.size as usize - APE_FOOTER_LEN);
    for _ in 0..footer.items {
        let Some(head) = old.get(position..position + 8) else { break };
        let len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let flags = u32::from_le_bytes(head[4..].try_into().unwrap());
        let Some(name_len) = old.get(position + 8..items_end).and_then(|rest| rest.iter().position(|&byte| byte == 0)) else { break };
        let name = String::from_utf8_lossy(&old[position + 8..position + 8 + name_len]).into_owned();
        let value_start = position + 9 + name_len;
        let Some(value) = old.get(value_start..value_start + len) else { break };
        position = value_start + len;
        if (flags >> 1) & 3 == 1 && !name.to_ascii_lowercase().starts_with("cover art (") {
            items.push((name, value.to_vec()));
        }
    }
    items
}

/// Tag APEv2 complet (en-tête, items, pied) ; `old` : l'ancien tag, s'il y en avait un.
pub(crate) fn apev2_tag(tags: &Tags, old: Option<&[u8]>) -> Vec<u8> {
    let mut items: Vec<Vec<u8>> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut numbers_done = [false; 2];
    for tag_item in tags.items() {
        let values: Vec<&str> = tag_item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect();
        if values.is_empty() {
            continue;
        }
        let key = &tag_item.key;
        let pairs = [(TagKey::TrackNumber, TagKey::TrackTotal), (TagKey::DiscNumber, TagKey::DiscTotal)];
        if let Some(index) = pairs.iter().position(|(number, total)| key == number || key == total) {
            if !numbers_done[index] {
                numbers_done[index] = true;
                let (number, total) = &pairs[index];
                let value = match (tags.get(number), tags.get(total)) {
                    (Some(number), Some(total)) => format!("{number}/{total}"),
                    (Some(number), None) => number.to_string(),
                    (None, Some(total)) => format!("/{total}"),
                    (None, None) => continue,
                };
                items.push(item(&item_name(number), 0, value.as_bytes()));
            }
            continue;
        }
        let name = item_name(key);
        if !valid_name(&name) || names.iter().any(|known| known.eq_ignore_ascii_case(&name)) {
            continue;
        }
        items.push(item(&name, 0, values.join("\0").as_bytes()));
        names.push(name);
    }
    let mut pictures_done = Vec::new();
    for picture in &tags.pictures {
        // Un seul item par type d'image.
        if pictures_done.contains(&picture.kind) {
            continue;
        }
        pictures_done.push(picture.kind);
        let data = picture_bytes(&picture.data);
        let file_name = if picture.description.is_empty() {
            let extension = if data.starts_with(b"\x89PNG") || picture.mime.ends_with("png") { "png" } else { "jpg" };
            format!("cover.{extension}")
        } else {
            picture.description.clone()
        };
        let mut value = file_name.into_bytes();
        value.push(0);
        value.extend_from_slice(data);
        items.push(item(&format!("Cover Art ({})", picture_name(picture.kind)), BINARY, &value));
    }
    for (name, value) in old.map(preserved_items).unwrap_or_default() {
        items.push(item(&name, BINARY, &value));
    }
    // Les petits items d'abord, comme le recommande la spécification.
    items.sort_by_key(Vec::len);
    let body: Vec<u8> = items.concat();
    let size = (body.len() + APE_FOOTER_LEN) as u32;
    let block = |flags: u32| {
        let mut out = b"APETAGEX".to_vec();
        out.extend_from_slice(&2000u32.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out
    };
    let mut tag = block(HAS_HEADER | IS_HEADER);
    tag.extend(body);
    tag.extend(block(HAS_HEADER));
    tag
}
