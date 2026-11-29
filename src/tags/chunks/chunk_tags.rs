//! Tags des formats à chunks. WAV et RF64 : liste `LIST`/`INFO` et chunk `id3 ` ; AIFF :
//! chunk `ID3 `, puis `NAME`, `AUTH`, `(c) `, `ANNO` ; DSF : ID3v2 désigné par l'en-tête ;
//! DFF : chunk `ID3 ` et `DIIN` (`DITI` titre, `DIAR` artiste) ; CAF : chunk `info`.
//! L'ID3v2, plus riche, l'emporte ; les autres champs le complètent.

use crate::tags::id3::read_id3v2;
use crate::tags::tag_keys::{caf_info_key, riff_info_key};
use crate::tags::tag_model::{TagKey, Tags};
use std::io::{self, Read, Seek, SeekFrom};

/// Chunk texte plus grand ignoré.
const MAX_TEXT: u64 = 1 << 20;
/// Chunks parcourus au plus.
const MAX_CHUNKS: usize = 4096;

fn read_vec(source: &mut (impl Read + Seek), position: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len as usize];
    source.seek(SeekFrom::Start(position))?;
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Texte des chunks : UTF-8 s'il est valide, sinon Latin-1 ; zéros finaux retirés.
fn chunk_text(bytes: &[u8]) -> String {
    let bytes = bytes.split(|&byte| byte == 0).next().unwrap_or(&[]);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim().to_string(),
        Err(_) => bytes.iter().map(|&byte| char::from(byte)).collect::<String>().trim().to_string(),
    }
}

/// ID3v2 à `position`, s'il y en a un.
fn id3v2_at(source: &mut (impl Read + Seek), position: u64) -> io::Result<Option<Tags>> {
    source.seek(SeekFrom::Start(position))?;
    read_id3v2(source)
}

/// ID3v2 complété par les champs propres au format.
fn combine(id3v2: Option<Tags>, native: Tags) -> Tags {
    match id3v2 {
        Some(mut tags) => {
            tags.merge_missing(native);
            tags
        }
        None => native,
    }
}

fn add_text(tags: &mut Tags, key: TagKey, text: String) {
    if text.is_empty() {
        return;
    }
    let total = match key {
        TagKey::TrackNumber => Some(TagKey::TrackTotal),
        TagKey::DiscNumber => Some(TagKey::DiscTotal),
        _ => None,
    };
    if let (Some(total), Some((number, count))) = (total, text.split_once('/')) {
        tags.add(key, number.trim());
        if !count.trim().is_empty() {
            tags.add(total, count.trim());
        }
    } else {
        tags.add(key, text);
    }
}

/// WAV, RF64 et BW64 : chunks petit-boutistes alignés sur 2 octets.
pub(crate) fn read_wave_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let mut native = Tags::default();
    let mut id3v2 = None;
    let mut position = start + 12;
    let mut ds64_data = None;
    for _ in 0..MAX_CHUNKS {
        if position + 8 > file_len {
            break;
        }
        let header = read_vec(source, position, 8)?;
        let id: [u8; 4] = header[..4].try_into().unwrap();
        let mut size = u64::from(u32::from_le_bytes(header[4..].try_into().unwrap()));
        let content = position + 8;
        match &id {
            b"ds64" if size >= 16 => {
                let fields = read_vec(source, content, 16)?;
                ds64_data = Some(u64::from_le_bytes(fields[8..16].try_into().unwrap()));
            }
            b"data" if size == 0xFFFF_FFFF => size = ds64_data.unwrap_or(file_len - content),
            b"LIST" if (4..=MAX_TEXT).contains(&size) => {
                let list = read_vec(source, content, size.min(file_len - content))?;
                if &list[..4] == b"INFO" {
                    read_info_list(&list[4..], &mut native);
                }
            }
            b"id3 " | b"ID3 " if id3v2.is_none() => id3v2 = id3v2_at(source, content)?,
            _ => {}
        }
        position = content + size + (size & 1);
    }
    Ok(combine(id3v2, native))
}

/// Sous-chunks de `LIST`/`INFO` : identifiant, taille, texte terminé par un zéro.
fn read_info_list(mut bytes: &[u8], tags: &mut Tags) {
    while bytes.len() >= 8 {
        let id: [u8; 4] = bytes[..4].try_into().unwrap();
        let size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let Some(text) = bytes.get(8..8 + size) else { break };
        add_text(tags, riff_info_key(&id), chunk_text(text));
        bytes = bytes.get(8 + size + (size & 1)..).unwrap_or(&[]);
    }
}

/// AIFF et AIFF-C : chunks gros-boutistes alignés sur 2 octets.
pub(crate) fn read_aiff_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let mut native = Tags::default();
    let mut id3v2 = None;
    let mut position = start + 12;
    for _ in 0..MAX_CHUNKS {
        if position + 8 > file_len {
            break;
        }
        let header = read_vec(source, position, 8)?;
        let id: [u8; 4] = header[..4].try_into().unwrap();
        let size = u64::from(u32::from_be_bytes(header[4..].try_into().unwrap()));
        let content = position + 8;
        let key = match &id {
            b"NAME" => Some(TagKey::Title),
            b"AUTH" => Some(TagKey::Artist),
            b"(c) " => Some(TagKey::Copyright),
            b"ANNO" => Some(TagKey::Comment),
            _ => None,
        };
        if let Some(key) = key
            && size <= MAX_TEXT
            && content + size <= file_len
        {
            let text = read_vec(source, content, size)?;
            add_text(&mut native, key, chunk_text(&text));
        } else if (&id == b"ID3 " || &id == b"id3 ") && id3v2.is_none() {
            id3v2 = id3v2_at(source, content)?;
        }
        position = content + size + (size & 1);
    }
    Ok(combine(id3v2, native))
}

/// DSF : l'en-tête `DSD ` donne la position de l'ID3v2 (0 sans tags).
pub(crate) fn read_dsf_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    if start + 28 > file_len {
        return Ok(Tags::default());
    }
    let header = read_vec(source, start, 28)?;
    let pointer = u64::from_le_bytes(header[20..28].try_into().unwrap());
    if pointer == 0 || pointer + 10 > file_len {
        return Ok(Tags::default());
    }
    Ok(id3v2_at(source, pointer)?.unwrap_or_default())
}

/// DFF (DSDIFF) : chunks à tailles 64 bits gros-boutistes, alignés sur 2 octets.
pub(crate) fn read_dff_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let mut native = Tags::default();
    let mut id3v2 = None;
    read_dff_chunks(source, start + 16, file_len, &mut native, &mut id3v2)?;
    Ok(combine(id3v2, native))
}

fn read_dff_chunks(source: &mut (impl Read + Seek), start: u64, end: u64, native: &mut Tags, id3v2: &mut Option<Tags>) -> io::Result<()> {
    let mut position = start;
    for _ in 0..MAX_CHUNKS {
        if position + 12 > end {
            break;
        }
        let header = read_vec(source, position, 12)?;
        let id: [u8; 4] = header[..4].try_into().unwrap();
        let size = u64::from_be_bytes(header[4..].try_into().unwrap());
        let content = position + 12;
        let Some(chunk_end) = content.checked_add(size).filter(|&chunk_end| chunk_end <= end) else { break };
        match &id {
            b"DIIN" => read_dff_chunks(source, content, chunk_end, native, id3v2)?,
            b"DITI" | b"DIAR" if (4..=MAX_TEXT).contains(&size) => {
                let bytes = read_vec(source, content, size)?;
                let len = (u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize).min(bytes.len() - 4);
                let key = if &id == b"DITI" { TagKey::Title } else { TagKey::Artist };
                add_text(native, key, chunk_text(&bytes[4..4 + len]));
            }
            b"ID3 " | b"id3 " if id3v2.is_none() => *id3v2 = id3v2_at(source, content)?,
            _ => {}
        }
        position = chunk_end + (size & 1);
    }
    Ok(())
}

/// CAF : chunk `info`, nombre d'entrées puis paires clé / valeur UTF-8 terminées par un zéro.
pub(crate) fn read_caf_tags(source: &mut (impl Read + Seek), start: u64, file_len: u64) -> io::Result<Tags> {
    let mut tags = Tags::default();
    let mut position = start + 8;
    for _ in 0..MAX_CHUNKS {
        if position + 12 > file_len {
            break;
        }
        let header = read_vec(source, position, 12)?;
        let id: [u8; 4] = header[..4].try_into().unwrap();
        let size = i64::from_be_bytes(header[4..].try_into().unwrap());
        let content = position + 12;
        // Taille -1 : chunk de données qui va jusqu'au bout du fichier.
        let Ok(size) = u64::try_from(size) else { break };
        if &id == b"info" && (4..=MAX_TEXT).contains(&size) && content + size <= file_len {
            let bytes = read_vec(source, content, size)?;
            let mut strings = bytes[4..].split(|&byte| byte == 0);
            while let (Some(key), Some(value)) = (strings.next(), strings.next()) {
                let key = String::from_utf8_lossy(key);
                add_text(&mut tags, caf_info_key(&key), String::from_utf8_lossy(value).trim().to_string());
            }
        }
        position = content.saturating_add(size);
    }
    Ok(tags)
}
