//! Commentaires Vorbis (FLAC, Ogg Vorbis, Opus, Speex, Ogg FLAC) : chaîne du vendeur, puis
//! des champs `NOM=valeur` en UTF-8, longueurs sur 32 bits petit-boutistes. Les images
//! sont des blocs PICTURE de FLAC encodés en base64 (`METADATA_BLOCK_PICTURE`), ou l'ancien
//! `COVERART` (image brute en base64).

use super::super::tag_keys::text_key;
use super::super::tag_model::{Picture, PictureData, PictureKind, TagKey, Tags};

/// Bloc PICTURE de FLAC (entiers gros-boutistes). `offset` : position du bloc dans le
/// fichier si l'image peut y être lue plus tard ; sinon les données sont copiées.
pub(crate) fn parse_flac_picture(block: &[u8], offset: Option<u64>, full_len: usize) -> Option<Picture> {
    let mut position = 0usize;
    let u32_next = |position: &mut usize| -> Option<u32> {
        let value = u32::from_be_bytes(block.get(*position..*position + 4)?.try_into().ok()?);
        *position += 4;
        Some(value)
    };
    let kind = PictureKind::from_code(u32_next(&mut position)?);
    let mime_len = u32_next(&mut position)? as usize;
    let mime = String::from_utf8_lossy(block.get(position..position.checked_add(mime_len)?)?).into_owned();
    position += mime_len;
    let description_len = u32_next(&mut position)? as usize;
    let description = String::from_utf8_lossy(block.get(position..position.checked_add(description_len)?)?).into_owned();
    position += description_len;
    for _ in 0..4 {
        u32_next(&mut position)?; // Largeur, hauteur, profondeur, couleurs.
    }
    let data_len = u32_next(&mut position)? as usize;
    let data = match offset {
        Some(offset) => {
            if position + data_len > full_len {
                return None;
            }
            PictureData::Deferred { offset: offset + position as u64, len: data_len as u64 }
        }
        None => PictureData::Loaded(block.get(position..position + data_len)?.to_vec()),
    };
    Some(Picture { kind, mime, description, data })
}

/// Décodage base64 (alphabet standard, remplissage facultatif, blancs ignorés).
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// Lit un bloc de commentaires (sans préfixe de paquet).
pub(crate) fn parse_vorbis_comment(bytes: &[u8]) -> Tags {
    let mut tags = Tags::default();
    let u32_at = |position: usize| bytes.get(position..position + 4).map(|value| u32::from_le_bytes(value.try_into().unwrap()) as usize);
    let Some(vendor_len) = u32_at(0) else { return tags };
    let mut position = 4 + vendor_len;
    let Some(count) = u32_at(position) else { return tags };
    position += 4;
    let mut cover_mime = None;
    let mut legacy_covers = Vec::new();
    for _ in 0..count {
        let Some(len) = u32_at(position) else { break };
        let Some(field) = bytes.get(position + 4..position + 4 + len) else { break };
        position += 4 + len;
        let field = String::from_utf8_lossy(field);
        let Some((name, value)) = field.split_once('=') else { continue };
        let upper = name.to_ascii_uppercase();
        match upper.as_str() {
            "METADATA_BLOCK_PICTURE" => {
                if let Some(block) = base64_decode(value)
                    && let Some(picture) = parse_flac_picture(&block, None, block.len())
                {
                    tags.pictures.push(picture);
                }
            }
            "COVERART" => legacy_covers.extend(base64_decode(value)),
            "COVERARTMIME" => cover_mime = Some(value.to_string()),
            _ => {
                if value.is_empty() {
                    continue;
                }
                let key = text_key(name);
                match key {
                    TagKey::TrackNumber | TagKey::DiscNumber if value.contains('/') => {
                        let total = if key == TagKey::TrackNumber { TagKey::TrackTotal } else { TagKey::DiscTotal };
                        let (number, count) = value.split_once('/').unwrap();
                        tags.add(key, number.trim());
                        if !count.trim().is_empty() && tags.get(&total).is_none() {
                            tags.add(total, count.trim());
                        }
                    }
                    _ => tags.add(key, value),
                }
            }
        }
    }
    for data in legacy_covers {
        tags.pictures.push(Picture {
            kind: PictureKind::FrontCover,
            mime: cover_mime.clone().unwrap_or_default(),
            description: String::new(),
            data: PictureData::Loaded(data),
        });
    }
    tags
}

/// Nom de champ valide : ASCII 0x20 à 0x7D sans `=`.
fn field_name(key: &TagKey) -> Option<String> {
    let name = match key {
        TagKey::Native(name) => name.as_str(),
        other => other.name(),
    };
    (!name.is_empty() && name.bytes().all(|byte| (0x20..=0x7D).contains(&byte) && byte != b'=')).then(|| name.to_string())
}

/// Bloc de commentaires (sans préfixe de paquet) : une entrée `NOM=valeur` par valeur.
/// `pictures_inside` : images en `METADATA_BLOCK_PICTURE` (Ogg) plutôt qu'en blocs FLAC.
pub(crate) fn build_vorbis_comment(tags: &Tags, vendor: &str, pictures_inside: bool) -> Vec<u8> {
    let mut fields: Vec<Vec<u8>> = Vec::new();
    for item in tags.items() {
        let Some(name) = field_name(&item.key) else { continue };
        for value in item.values.iter().filter(|value| !value.is_empty()) {
            fields.push(format!("{name}={value}").into_bytes());
        }
    }
    if pictures_inside {
        for picture in &tags.pictures {
            let mut field = b"METADATA_BLOCK_PICTURE=".to_vec();
            field.extend(base64_encode(&build_flac_picture(picture)).into_bytes());
            fields.push(field);
        }
    }
    let mut out = (vendor.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(vendor.as_bytes());
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for field in fields {
        out.extend_from_slice(&(field.len() as u32).to_le_bytes());
        out.extend(field);
    }
    out
}

/// Chaîne du vendeur d'un bloc de commentaires.
pub(crate) fn vorbis_vendor(bytes: &[u8]) -> Option<String> {
    let len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    Some(String::from_utf8_lossy(bytes.get(4..4 + len)?).into_owned())
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, &byte)| acc | (u32::from(byte) << (16 - 8 * index)));
        for index in 0..4 {
            out.push(if index <= chunk.len() { char::from(ALPHABET[(value >> (18 - 6 * index)) as usize & 63]) } else { '=' });
        }
    }
    out
}

/// Largeur, hauteur et profondeur (bits par pixel) d'une image PNG, JPEG ou GIF ; zéros si
/// le format n'est pas reconnu.
fn image_dimensions(data: &[u8]) -> (u32, u32, u32) {
    let be32 = |at: usize| data.get(at..at + 4).map_or(0, |bytes| u32::from_be_bytes(bytes.try_into().unwrap()));
    let be16 = |at: usize| data.get(at..at + 2).map_or(0, |bytes| u32::from(u16::from_be_bytes(bytes.try_into().unwrap())));
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.get(12..16) == Some(b"IHDR") {
        let bit_depth = u32::from(data.get(24).copied().unwrap_or(8));
        let channels = match data.get(25) {
            Some(2) => 3,
            Some(4) => 2,
            Some(6) => 4,
            _ => 1,
        };
        return (be32(16), be32(20), bit_depth * channels);
    }
    if data.starts_with(b"GIF8") && data.len() >= 10 {
        return (u32::from(u16::from_le_bytes([data[6], data[7]])), u32::from(u16::from_le_bytes([data[8], data[9]])), 8);
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        let mut at = 2;
        while at + 4 <= data.len() && data[at] == 0xFF {
            let marker = data[at + 1];
            let len = be16(at + 2) as usize;
            // Débuts de trame (SOF), hors DHT, JPG et DAC.
            if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                let components = u32::from(data.get(at + 9).copied().unwrap_or(3));
                return (be16(at + 7), be16(at + 5), 8 * components);
            }
            at += 2 + len;
        }
    }
    (0, 0, 0)
}

/// Bloc PICTURE de FLAC (sans en-tête de bloc) d'une image chargée.
pub(crate) fn build_flac_picture(picture: &Picture) -> Vec<u8> {
    let data = crate::tags::write::picture_bytes(&picture.data);
    let mime = crate::tags::id3::picture_mime(&picture.mime, data);
    let (width, height, depth) = image_dimensions(data);
    let mut block = u32::from(picture.kind.code()).to_be_bytes().to_vec();
    block.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    block.extend_from_slice(mime.as_bytes());
    block.extend_from_slice(&(picture.description.len() as u32).to_be_bytes());
    block.extend_from_slice(picture.description.as_bytes());
    for value in [width, height, depth, 0, data.len() as u32] {
        block.extend_from_slice(&value.to_be_bytes());
    }
    block.extend_from_slice(data);
    block
}
