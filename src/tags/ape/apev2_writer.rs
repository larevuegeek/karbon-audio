//! Écriture d'un tag APEv2 : en-tête, items, pied. Noms usuels (`Title`, `Artist`,
//! `Album Artist`, `Year`, `Track` « 3/12 »…), sinon le nom canonique ; valeurs multiples
//! séparées par un octet nul ; images en items binaires `Cover Art (…)` (nom de fichier,
//! zéro, données). Les items binaires qui ne sont pas des images sont recopiés depuis
//! l'ancien tag. APEv2 secondaire d'un MP3 : seuls ses items existants sont mis à jour.

use super::apev2_reader::{APE_FOOTER_LEN, ApeFooter, parse_ape_items, picture_kind};
use crate::tags::tag_keys::text_key;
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
    ape_block(&items)
}

/// En-tête, items, pied.
fn ape_block(items: &[Vec<u8>]) -> Vec<u8> {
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

/// Valeurs non vides d'un champ ; un nom natif se compare sans casse.
pub(crate) fn field_values<'a>(tags: &'a Tags, key: &TagKey) -> Vec<&'a str> {
    let item = tags.items().iter().find(|item| match (&item.key, key) {
        (TagKey::Native(name), TagKey::Native(wanted)) => name.eq_ignore_ascii_case(wanted),
        (known, wanted) => known == wanted,
    });
    item.map(|item| item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect()).unwrap_or_default()
}

/// Champs couverts par une clé d'item : le total suit le numéro (« 3/12 »).
fn covered_keys(key: TagKey, separate_totals: [bool; 2]) -> Vec<TagKey> {
    match key {
        TagKey::TrackNumber if !separate_totals[0] => vec![TagKey::TrackNumber, TagKey::TrackTotal],
        TagKey::DiscNumber if !separate_totals[1] => vec![TagKey::DiscNumber, TagKey::DiscTotal],
        key => vec![key],
    }
}

/// APEv2 secondaire (MP3…) mis à jour sur place : seuls ses items existants changent,
/// d'après l'écart entre `before` (tags lus) et `tags` ; rien n'est ajouté, un champ vidé
/// est retiré, les images ne changent que si `pictures_changed`. Inchangé ou abîmé : `old`
/// recopié octet pour octet.
pub(crate) fn secondary_apev2_tag(old: &[u8], tags: &Tags, before: &Tags, pictures_changed: bool) -> Vec<u8> {
    let Some(old_items) = parse_ape_items(old) else { return old.to_vec() };
    let keys: Vec<Option<TagKey>> = old_items.iter().map(|item| item.is_text().then(|| text_key(&item.name))).collect();
    let separate_totals = [TagKey::TrackTotal, TagKey::DiscTotal].map(|total| keys.contains(&Some(total)));
    let mut changed = false;
    let mut items: Vec<Vec<u8>> = Vec::new();
    let mut written: Vec<TagKey> = Vec::new();
    let mut pictures_used = vec![false; tags.pictures.len()];
    for (old_item, key) in old_items.iter().zip(keys) {
        if let Some(key) = key {
            let covered = covered_keys(key.clone(), separate_totals);
            if covered.iter().all(|key| field_values(tags, key) == field_values(before, key)) {
                items.push(old_item.raw.to_vec());
                continue;
            }
            changed = true;
            // Même champ en double dans l'ancien tag : écrit une fois.
            if written.contains(&key) {
                continue;
            }
            written.push(key.clone());
            let value = if covered.len() == 2 {
                let [number, total] = [&covered[0], &covered[1]].map(|key| field_values(tags, key).first().map(|value| value.trim()));
                match (number, total) {
                    (Some(number), Some(total)) => format!("{number}/{total}"),
                    (Some(number), None) => number.to_string(),
                    (None, Some(total)) => format!("/{total}"),
                    (None, None) => continue,
                }
            } else {
                let values = field_values(tags, &key);
                if values.is_empty() {
                    continue;
                }
                values.join("\0")
            };
            items.push(item(&old_item.name, old_item.flags, value.as_bytes()));
            continue;
        }
        let kind = old_item.is_binary().then(|| picture_kind(&old_item.name)).flatten();
        let Some(kind) = kind.filter(|_| pictures_changed) else {
            items.push(old_item.raw.to_vec());
            continue;
        };
        // Image : remplacée par celle du même type, retirée s'il n'y en a plus.
        let name_len = old_item.value.iter().position(|&byte| byte == 0).map_or(0, |end| end + 1);
        let (file_name, old_data) = old_item.value.split_at(name_len.min(old_item.value.len()));
        let Some(index) = tags.pictures.iter().enumerate().position(|(index, picture)| picture.kind == kind && !pictures_used[index]) else {
            changed = true;
            continue;
        };
        pictures_used[index] = true;
        let data = picture_bytes(&tags.pictures[index].data);
        if data == old_data {
            items.push(old_item.raw.to_vec());
        } else {
            changed = true;
            let mut value = file_name.to_vec();
            value.extend_from_slice(data);
            items.push(item(&old_item.name, old_item.flags, &value));
        }
    }
    if changed { ape_block(&items) } else { old.to_vec() }
}
