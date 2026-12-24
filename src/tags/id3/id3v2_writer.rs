//! Écriture d'un tag ID3v2.3 ou 2.4, inverse de la lecture : frames texte, `TXXX`, `COMM`,
//! `USLT`, `UFID` (MusicBrainz), `TIPL`/`IPLS`, `TMCL`, URL et `APIC`. Textes en UTF-8 en
//! 2.4 ; en 2.3, ISO-8859-1 si possible, sinon UTF-16 avec BOM. Valeurs multiples séparées
//! par un octet nul (deux en UTF-16).
//!
//! Les frames que le modèle ne représente pas (`POPM`, `PCNT`, `PRIV`, `GEOB`, `MCDI`,
//! `CHAP`, `CTOC`, `SYLT`, `RVA2`, `UFID` d'un autre propriétaire…) sont recopiées depuis
//! l'ancien tag, converties vers la version écrite. Une frame marquée « à écarter si le tag
//! change », ou compressée ou chiffrée dans une autre version, est abandonnée.

use super::id3v2_reader::{HEADER_LEN, Id3v2Header, frame_size_v24, unsynchronise};
use crate::tags::tag_keys::{id3v2_text_frame, id3v2_txxx_description, id3v22_to_id3v23, involvement_role};
use crate::tags::tag_model::{TagKey, Tags, resolved_mime};
use crate::tags::write::{Id3v2Version, picture_bytes};

/// Encodage d'une frame : UTF-8 en 2.4 ; en 2.3, ISO-8859-1 si tous les textes s'y
/// écrivent, sinon UTF-16 avec BOM.
fn frame_encoding(texts: &[&str], v24: bool) -> u8 {
    if v24 {
        3
    } else if texts.iter().all(|text| text.chars().all(|c| u32::from(c) <= 0xFF)) {
        0
    } else {
        1
    }
}

fn encode_with(text: &str, encoding: u8) -> Vec<u8> {
    match encoding {
        0 => text.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect(),
        1 => [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        _ => text.as_bytes().to_vec(),
    }
}

fn terminator(encoding: u8) -> &'static [u8] {
    if encoding == 1 { &[0, 0] } else { &[0] }
}

/// Textes séparés par le terminateur de l'encodage.
fn joined(encoding: u8, texts: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, text) in texts.iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(terminator(encoding));
        }
        out.extend(encode_with(text, encoding));
    }
    out
}

fn text_frame(texts: &[&str], v24: bool) -> Vec<u8> {
    let encoding = frame_encoding(texts, v24);
    let mut body = vec![encoding];
    body.extend(joined(encoding, texts));
    body
}

/// `TXXX`, `WXXX` : description terminée puis valeurs.
fn described_frame(description: &str, texts: &[&str], v24: bool, latin_values: bool) -> Vec<u8> {
    let mut all = vec![description];
    if !latin_values {
        all.extend_from_slice(texts);
    }
    let encoding = frame_encoding(&all, v24);
    let mut body = vec![encoding];
    body.extend(encode_with(description, encoding));
    body.extend_from_slice(terminator(encoding));
    if latin_values {
        body.extend(texts.first().map_or(Vec::new(), |url| url.bytes().collect()));
    } else {
        body.extend(joined(encoding, texts));
    }
    body
}

/// `COMM`, `USLT` : langue, description, texte.
fn language_frame(description: &str, text: &str, v24: bool) -> Vec<u8> {
    let encoding = frame_encoding(&[description, text], v24);
    let mut body = vec![encoding];
    body.extend_from_slice(b"eng");
    body.extend(encode_with(description, encoding));
    body.extend_from_slice(terminator(encoding));
    body.extend(encode_with(text, encoding));
    body
}

fn frame(id: &str, body: &[u8], v24: bool) -> Vec<u8> {
    let mut out = id.as_bytes().to_vec();
    out.extend(size_field(body.len(), v24));
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(body);
    out
}

fn size_field(size: usize, synchsafe: bool) -> [u8; 4] {
    let size = size as u32;
    if synchsafe { [(size >> 21) as u8 & 0x7F, (size >> 14) as u8 & 0x7F, (size >> 7) as u8 & 0x7F, size as u8 & 0x7F] } else { size.to_be_bytes() }
}

/// « 3/12 » à partir d'un numéro et d'un total.
fn numbered(tags: &Tags, number: TagKey, total: TagKey) -> Option<String> {
    let number = tags.get(&number).map(str::trim).filter(|value| !value.is_empty());
    let total = tags.get(&total).map(str::trim).filter(|value| !value.is_empty());
    match (number, total) {
        (Some(number), Some(total)) => Some(format!("{number}/{total}")),
        (Some(number), None) => Some(number.to_string()),
        (None, Some(total)) => Some(format!("/{total}")),
        (None, None) => None,
    }
}

/// Type MIME écrit : rangé, deviné d'après les octets s'il manque ou est incomplet, JPEG
/// à défaut.
pub(crate) fn picture_mime(mime: &str, data: &[u8]) -> String {
    let mime = resolved_mime(mime, data);
    if mime.is_empty() { "image/jpeg".to_string() } else { mime }
}

fn is_frame_id(id: &str) -> bool {
    id.len() == 4 && id.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// Frames tirées des tags, dans l'ordre des champs.
fn tag_frames(tags: &Tags, v24: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut done_numbers = [false; 3];
    let mut involvements: Vec<(String, String)> = Vec::new();
    let mut musicians: Vec<(String, String)> = Vec::new();
    for item in tags.items() {
        let values: Vec<&str> = item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect();
        if values.is_empty() {
            continue;
        }
        let key = &item.key;
        let numbers = [
            (TagKey::TrackNumber, TagKey::TrackTotal, "TRCK"),
            (TagKey::DiscNumber, TagKey::DiscTotal, "TPOS"),
            (TagKey::MovementNumber, TagKey::MovementTotal, "MVIN"),
        ];
        if let Some(index) = numbers.iter().position(|(number, total, _)| key == number || key == total) {
            if !done_numbers[index] {
                done_numbers[index] = true;
                let (number, total, id) = &numbers[index];
                if let Some(value) = numbered(tags, number.clone(), total.clone()) {
                    out.extend(frame(id, &text_frame(&[&value], v24), v24));
                }
            }
            continue;
        }
        if let Some(role) = involvement_role(key) {
            involvements.extend(values.iter().map(|name| (role.clone(), (*name).to_string())));
            continue;
        }
        match key {
            TagKey::Date | TagKey::OriginalDate => {
                let date = values[0];
                if v24 {
                    let id = if *key == TagKey::Date { "TDRC" } else { "TDOR" };
                    out.extend(frame(id, &text_frame(&values, v24), v24));
                } else {
                    let year: String = date.chars().take(4).collect();
                    let id = if *key == TagKey::Date { "TYER" } else { "TORY" };
                    out.extend(frame(id, &text_frame(&[&year], v24), v24));
                    // Jour et mois (JJMM) d'une date complète.
                    let parts: Vec<&str> = date.split('-').collect();
                    if *key == TagKey::Date && parts.len() >= 3 && parts[1].len() == 2 && parts[2].len() >= 2 {
                        let day_month = format!("{}{}", &parts[2][..2], parts[1]);
                        out.extend(frame("TDAT", &text_frame(&[&day_month], v24), v24));
                    }
                }
            }
            TagKey::Comment => {
                for value in &values {
                    out.extend(frame("COMM", &language_frame("", value, v24), v24));
                }
            }
            TagKey::Lyrics => out.extend(frame("USLT", &language_frame("", values[0], v24), v24)),
            TagKey::MusicBrainzTrackId => {
                let mut body = b"http://musicbrainz.org\0".to_vec();
                body.extend_from_slice(values[0].as_bytes());
                out.extend(frame("UFID", &body, v24));
            }
            TagKey::Performer if v24 => {
                for value in &values {
                    // « Nom (rôle) » : liste des musiciens ; sinon TXXX.
                    match value.strip_suffix(')').and_then(|rest| rest.rsplit_once(" (")) {
                        Some((name, role)) => musicians.push((role.to_string(), name.to_string())),
                        None => out.extend(frame("TXXX", &described_frame("PERFORMER", &[value], v24, false), v24)),
                    }
                }
            }
            TagKey::Native(name) => {
                if let Some(description) = name.strip_prefix("COMM:") {
                    for value in &values {
                        out.extend(frame("COMM", &language_frame(description, value, v24), v24));
                    }
                } else if let Some(description) = name.strip_prefix("WXXX:") {
                    out.extend(frame("WXXX", &described_frame(description, &values[..1], v24, true), v24));
                } else if is_frame_id(name) && name.starts_with('W') {
                    out.extend(frame(name, values[0].as_bytes(), v24));
                } else if is_frame_id(name) && name.starts_with('T') && name != "TXXX" {
                    out.extend(frame(name, &text_frame(&values, v24), v24));
                } else {
                    out.extend(frame("TXXX", &described_frame(&id3v2_txxx_description(key), &values, v24, false), v24));
                }
            }
            _ => match id3v2_text_frame(key, v24) {
                Some(id) => out.extend(frame(id, &text_frame(&values, v24), v24)),
                None => out.extend(frame("TXXX", &described_frame(&id3v2_txxx_description(key), &values, v24, false), v24)),
            },
        }
    }
    for (id, pairs) in [(if v24 { "TIPL" } else { "IPLS" }, involvements), ("TMCL", musicians)] {
        if !pairs.is_empty() {
            let texts: Vec<&str> = pairs.iter().flat_map(|(role, name)| [role.as_str(), name.as_str()]).collect();
            out.extend(frame(id, &text_frame(&texts, v24), v24));
        }
    }
    for picture in &tags.pictures {
        let encoding = frame_encoding(&[&picture.description], v24);
        let mut body = vec![encoding];
        body.extend(picture_mime(&picture.mime, picture_bytes(&picture.data)).bytes());
        body.push(0);
        body.push(picture.kind.code());
        body.extend(encode_with(&picture.description, encoding));
        body.extend_from_slice(terminator(encoding));
        body.extend_from_slice(picture_bytes(&picture.data));
        out.extend(frame("APIC", &body, v24));
    }
    out
}

/// Frame de l'ancien tag représentée par le modèle (donc réécrite depuis les tags).
fn is_managed(id: &str, data: &[u8], v24: bool) -> bool {
    match id {
        "TIME" | "TRDA" | "TSIZ" => v24, // Dates 2.3 non lues : gardées en 2.3, abandonnées en 2.4.
        "UFID" => data.starts_with(b"http://musicbrainz.org\0"),
        "COMM" | "USLT" | "APIC" | "TXXX" | "TIPL" | "IPLS" | "TMCL" | "GRP1" | "MVNM" | "MVIN" => true,
        _ => id.starts_with('T') || id.starts_with('W'),
    }
}

/// Frames de l'ancien tag (`bytes` commence à `ID3`) que le modèle ne représente pas,
/// réencodées pour la version écrite.
pub(crate) fn preserved_frames(bytes: &[u8], version: Id3v2Version) -> Vec<u8> {
    let v24 = version == Id3v2Version::V24;
    let target = if v24 { 4 } else { 3 };
    let mut out = Vec::new();
    let Some(header) = Id3v2Header::parse(bytes) else { return out };
    let end = (HEADER_LEN + header.size).min(bytes.len());
    let tag_unsync = header.flags & 0x80 != 0;
    let owned;
    let body = if tag_unsync && header.version < 4 {
        owned = unsynchronise(&bytes[HEADER_LEN..end]);
        owned.as_slice()
    } else {
        &bytes[HEADER_LEN..end]
    };
    let mut position = 0usize;
    if header.flags & 0x40 != 0 && header.version >= 3 {
        let Some(ext) = body.get(..4) else { return out };
        position = if header.version == 3 { 4 + u32::from_be_bytes(ext.try_into().unwrap()) as usize } else { super::synchsafe(ext) as usize };
    }
    let (id_len, header_len) = if header.version == 2 { (3, 6) } else { (4, 10) };
    let mut read = |at: usize, len: usize| body.get(at..at.checked_add(len)?).map(<[u8]>::to_vec);
    while position + header_len <= body.len() {
        let frame_header = &body[position..position + header_len];
        if frame_header[0] == 0 {
            break;
        }
        let size = match header.version {
            2 => (usize::from(frame_header[3]) << 16) | (usize::from(frame_header[4]) << 8) | usize::from(frame_header[5]),
            3 => u32::from_be_bytes(frame_header[4..8].try_into().unwrap()) as usize,
            _ => frame_size_v24(position, body.len(), &frame_header[4..8], &mut read),
        };
        let data_start = position + header_len;
        let Some(data_end) = data_start.checked_add(size).filter(|&end| end <= body.len()) else { break };
        position = data_end;
        let raw_id = std::str::from_utf8(&frame_header[..id_len]).unwrap_or("");
        let id = if header.version == 2 { id3v22_to_id3v23(raw_id) } else { raw_id.to_string() };
        if !is_frame_id(&id) {
            continue; // Identifiant invalide ou frame 2.2 sans équivalent.
        }
        let flags = if header.version == 2 { 0 } else { u16::from_be_bytes([frame_header[8], frame_header[9]]) };
        let (discard_on_change, compressed, encrypted, grouped, unsync, length_indicator) = match header.version {
            3 => (flags & 0x8000 != 0, flags & 0x80 != 0, flags & 0x40 != 0, flags & 0x20 != 0, false, false),
            4 => (flags & 0x4000 != 0, flags & 0x08 != 0, flags & 0x04 != 0, flags & 0x40 != 0, flags & 0x02 != 0 || tag_unsync, flags & 0x01 != 0),
            _ => (false, false, false, false, false, false),
        };
        if discard_on_change {
            continue;
        }
        let raw = &body[data_start..data_end];
        if compressed || encrypted {
            // Contenu illisible : recopié tel quel seulement dans la même version.
            if header.version == target && !unsync && !is_managed(&id, &[], v24) {
                out.extend_from_slice(&body[position - size - header_len..position]);
            }
            continue;
        }
        let mut data = raw.get(usize::from(grouped) + if length_indicator { 4 } else { 0 }..).unwrap_or(&[]).to_vec();
        if unsync {
            data = unsynchronise(&data);
        }
        if is_managed(&id, &data, v24) {
            continue;
        }
        // Sous-frames des chapitres : leurs tailles suivent la version du tag.
        if matches!(id.as_str(), "CHAP" | "CTOC") && header.version != target {
            data = converted_sub_frames(&id, &data, header.version, v24);
        }
        out.extend(frame(&id, &data, v24));
    }
    out
}

/// `CHAP` ou `CTOC` dont les sous-frames sont réencodées pour l'autre version ; une
/// sous-frame à drapeaux de format (compression, chiffrement…) est abandonnée.
fn converted_sub_frames(id: &str, data: &[u8], from: u8, v24: bool) -> Vec<u8> {
    let Some(start) = sub_frames_start(id, data) else { return data.to_vec() };
    let mut out = data[..start].to_vec();
    let mut rest = &data[start..];
    while rest.len() >= 10 && rest[0] != 0 {
        let field = &rest[4..8];
        let size = if from == 4 && field.iter().all(|&byte| byte & 0x80 == 0) { super::synchsafe(field) } else { u32::from_be_bytes(field.try_into().unwrap()) } as usize;
        let Some(body) = rest.get(10..10 + size) else { break };
        let sub_id = std::str::from_utf8(&rest[..4]).unwrap_or("");
        if rest[9] == 0 && is_frame_id(sub_id) {
            out.extend(frame(sub_id, body, v24));
        }
        rest = &rest[10 + size..];
    }
    out
}

/// Début des sous-frames : après l'identifiant et les temps (`CHAP`), ou après la liste des
/// enfants (`CTOC`).
fn sub_frames_start(id: &str, data: &[u8]) -> Option<usize> {
    let id_end = data.iter().position(|&byte| byte == 0)? + 1;
    if id == "CHAP" {
        return (data.len() >= id_end + 16).then_some(id_end + 16);
    }
    let count = *data.get(id_end + 1)?;
    let mut position = id_end + 2;
    for _ in 0..count {
        position += data.get(position..)?.iter().position(|&byte| byte == 0)? + 1;
    }
    Some(position)
}

/// Frames du nouveau tag : celles des tags, puis celles de l'ancien que le modèle ne
/// représente pas.
pub(crate) fn id3v2_frames(tags: &Tags, old_tags: &[Vec<u8>], version: Id3v2Version) -> Vec<u8> {
    let mut frames = tag_frames(tags, version == Id3v2Version::V24);
    let mut seen: Vec<Vec<u8>> = Vec::new();
    for old in old_tags {
        let preserved = preserved_frames(old, version);
        // Une frame identique dans deux tags successifs n'est gardée qu'une fois.
        let mut position = 0;
        while position + 10 <= preserved.len() {
            let size = if version == Id3v2Version::V24 { super::synchsafe(&preserved[position + 4..position + 8]) as usize } else { u32::from_be_bytes(preserved[position + 4..position + 8].try_into().unwrap()) as usize };
            let whole = preserved[position..position + 10 + size].to_vec();
            if !seen.contains(&whole) {
                frames.extend_from_slice(&whole);
                seen.push(whole);
            }
            position += 10 + size;
        }
    }
    frames
}

/// Tag complet : en-tête, frames, puis remplissage nul jusqu'à `body_len` octets de corps.
pub(crate) fn id3v2_tag(frames: &[u8], version: Id3v2Version, body_len: usize) -> Vec<u8> {
    let mut tag = b"ID3".to_vec();
    tag.push(if version == Id3v2Version::V24 { 4 } else { 3 });
    tag.extend_from_slice(&[0, 0]);
    tag.extend(size_field(body_len, true));
    tag.extend_from_slice(frames);
    tag.resize(HEADER_LEN + body_len, 0);
    tag
}
