//! Chapitres d'ID3v2 (« ID3v2 Chapter Frame Addendum ») : `CHAP` porte une plage de temps et
//! ses sous-frames (`TIT2`, `WXXX`), `CTOC` l'ordre des chapitres.

use super::id3v2_reader::{decode, synchsafe, take_terminated, text_values, visit_id3v2_frames};
use crate::tags::chapters::Chapter;
use std::io::{self, Read, Seek};

struct RawChapter {
    id: Vec<u8>,
    chapter: Chapter,
}

struct TableOfContents {
    id: Vec<u8>,
    top_level: bool,
    children: Vec<Vec<u8>>,
}

/// Chapitres du tag ID3v2 à la position courante, la source laissée après lui ; `None` sans
/// tag. Ordre de la table des matières principale (`CTOC`), sinon ordre des débuts.
pub(crate) fn read_id3v2_chapters(source: &mut (impl Read + Seek)) -> io::Result<Option<Vec<Chapter>>> {
    let mut chapters = Vec::new();
    let mut tables = Vec::new();
    let found = visit_id3v2_frames(source, &mut |id, data, version| match id {
        "CHAP" => chapters.extend(parse_chap(data, version)),
        "CTOC" => tables.extend(parse_ctoc(data)),
        _ => {}
    })?;
    Ok(found.then(|| ordered(chapters, &tables)))
}

fn ordered(mut chapters: Vec<RawChapter>, tables: &[TableOfContents]) -> Vec<Chapter> {
    chapters.sort_by(|a, b| a.chapter.start_seconds.total_cmp(&b.chapter.start_seconds));
    // Table principale : marquée comme telle, sinon une table qu'aucune autre ne contient.
    let top = tables.iter().find(|table| table.top_level).or_else(|| tables.iter().find(|table| !tables.iter().any(|other| other.children.contains(&table.id))));
    let mut order: Vec<Vec<u8>> = Vec::new();
    if let Some(top) = top {
        let mut visited = vec![top.id.clone()];
        flatten(top, tables, &mut visited, &mut order);
    }
    let mut out = Vec::with_capacity(chapters.len());
    for id in &order {
        if let Some(index) = chapters.iter().position(|raw| &raw.id == id) {
            out.push(chapters.remove(index).chapter);
        }
    }
    // Chapitres hors de la table : à la suite, dans l'ordre des débuts.
    out.extend(chapters.into_iter().map(|raw| raw.chapter));
    out
}

/// Identifiants des chapitres d'une table, sous-tables dépliées (sans boucle).
fn flatten(table: &TableOfContents, tables: &[TableOfContents], visited: &mut Vec<Vec<u8>>, order: &mut Vec<Vec<u8>>) {
    for child in &table.children {
        match tables.iter().find(|other| &other.id == child) {
            Some(sub) if !visited.contains(&sub.id) => {
                visited.push(sub.id.clone());
                flatten(sub, tables, visited, order);
            }
            Some(_) => {}
            None => order.push(child.clone()),
        }
    }
}

/// Identifiant terminé par un octet nul, et le reste.
fn element_id(data: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let end = data.iter().position(|&byte| byte == 0)?;
    Some((data[..end].to_vec(), &data[end + 1..]))
}

fn parse_chap(data: &[u8], version: u8) -> Option<RawChapter> {
    let (id, rest) = element_id(data)?;
    let times = rest.get(..16)?;
    let start = u32::from_be_bytes(times[..4].try_into().unwrap());
    let end = u32::from_be_bytes(times[4..8].try_into().unwrap());
    let mut chapter = Chapter { start_seconds: f64::from(start) / 1000.0, end_seconds: (end > start).then(|| f64::from(end) / 1000.0), title: None, url: None };
    for (sub_id, sub_data) in sub_frames(&rest[16..], version) {
        match sub_id {
            b"TIT2" => chapter.title = text_values(sub_data).1.into_iter().map(|title| title.trim().to_string()).find(|title| !title.is_empty()),
            b"WXXX" => {
                let Some((&encoding, body)) = sub_data.split_first() else { continue };
                let (_, url) = take_terminated(encoding, body);
                let url = decode(0, url).trim_end_matches('\0').trim().to_string();
                if !url.is_empty() {
                    chapter.url = Some(url);
                }
            }
            _ => {}
        }
    }
    Some(RawChapter { id, chapter })
}

fn parse_ctoc(data: &[u8]) -> Option<TableOfContents> {
    let (id, rest) = element_id(data)?;
    let (&flags, rest) = rest.split_first()?;
    let (&count, mut rest) = rest.split_first()?;
    let mut children = Vec::with_capacity(count.into());
    for _ in 0..count {
        let (child, next) = element_id(rest)?;
        children.push(child);
        rest = next;
    }
    Some(TableOfContents { id, top_level: flags & 0x02 != 0, children })
}

/// Sous-frames d'une frame `CHAP` (en-têtes de 10 octets ; tailles synchsafe en 2.4).
fn sub_frames(mut data: &[u8], version: u8) -> Vec<(&[u8; 4], &[u8])> {
    let mut frames = Vec::new();
    while data.len() >= 10 && data[0] != 0 {
        let id: &[u8; 4] = data[..4].try_into().unwrap();
        let field = &data[4..8];
        let size = if version == 4 && field.iter().all(|&byte| byte & 0x80 == 0) { synchsafe(field) } else { u32::from_be_bytes(field.try_into().unwrap()) } as usize;
        let Some(body) = data.get(10..10 + size) else { break };
        frames.push((id, body));
        data = &data[10 + size..];
    }
    frames
}
