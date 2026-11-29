//! Écriture des tags ASF (WMA). L'objet d'en-tête est reconstruit :
//!
//! - description du contenu : titre, premier artiste (`Author`), copyright, commentaire
//!   (`Description`), classement d'origine conservé ;
//! - description étendue : les autres champs (`WM/…`), une valeur chacun, et les images de
//!   64 Kio au plus (`WM/Picture`) ;
//! - extension d'en-tête, Metadata Library : valeurs supplémentaires, images plus grandes,
//!   et les enregistrements d'origine propres à un flux ou à une langue, ou binaires.
//!
//! Type d'origine gardé quand la valeur s'y prête (entier, booléen), sinon chaîne. Les
//! attributs binaires et GUID d'origine sont recopiés. Sur place : un objet Padding en fin
//! d'en-tête absorbe la différence. Sinon réécriture, avec mise à jour de la taille du
//! fichier dans File Properties ; les index ASF désignent des paquets, pas des positions.

use super::asf_tag_reader::{utf16, value_text};
use crate::source::format::asf::{
    CONTENT_DESCRIPTION, EXTENDED_CONTENT_DESCRIPTION, FILE_PROPERTIES, HEADER_EXTENSION, HEADER_EXTENSION_RESERVED, HEADER_OBJECT, METADATA, METADATA_LIBRARY, PADDING,
};
use crate::tags::tag_keys::asf_attribute_name;
use crate::tags::tag_model::{TagKey, Tags};
use crate::tags::write::file_rewrite::{copy_range, patch_in_place, read_range, rewrite_atomically};
use crate::tags::write::{WriteOptions, WriteOutcome, picture_bytes};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// En-tête ASF plus grand refusé.
const MAX_HEADER: u64 = 256 << 20;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn object(guid: &[u8; 16], content: &[u8]) -> Vec<u8> {
    let mut out = guid.to_vec();
    out.extend_from_slice(&((content.len() + 24) as u64).to_le_bytes());
    out.extend_from_slice(content);
    out
}

/// Objets enfants : (GUID, objet complet).
fn objects(bytes: &[u8]) -> Vec<([u8; 16], &[u8])> {
    let mut found = Vec::new();
    let mut position = 0;
    while position + 24 <= bytes.len() {
        let size = u64::from_le_bytes(bytes[position + 16..position + 24].try_into().unwrap()) as usize;
        if size < 24 || position + size > bytes.len() {
            break;
        }
        found.push((bytes[position..position + 16].try_into().unwrap(), &bytes[position..position + size]));
        position += size;
    }
    found
}

/// Attribut : nom, type, valeur, langue et flux (Metadata Library).
#[derive(Clone)]
struct Attribute {
    name: String,
    kind: u16,
    value: Vec<u8>,
    language: u16,
    stream: u16,
}

fn extended_attributes(content: &[u8]) -> Vec<Attribute> {
    let mut found = Vec::new();
    let u16_at = |at: usize| content.get(at..at + 2).map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]));
    let Some(count) = u16_at(0) else { return found };
    let mut position = 2;
    for _ in 0..count {
        let Some(name_len) = u16_at(position) else { break };
        let name_end = position + 2 + usize::from(name_len);
        let (Some(kind), Some(value_len)) = (u16_at(name_end), u16_at(name_end + 2)) else { break };
        let value_start = name_end + 4;
        let Some(value) = content.get(value_start..value_start + usize::from(value_len)) else { break };
        found.push(Attribute { name: utf16(&content[position + 2..name_end]), kind, value: value.to_vec(), language: 0, stream: 0 });
        position = value_start + usize::from(value_len);
    }
    found
}

fn library_records(content: &[u8]) -> Vec<Attribute> {
    let mut found = Vec::new();
    let Some(count) = content.get(..2).map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]])) else { return found };
    let mut position = 2;
    for _ in 0..count {
        let Some(fields) = content.get(position..position + 12) else { break };
        let field = |at: usize| u16::from_le_bytes([fields[at], fields[at + 1]]);
        let name_len = usize::from(field(4));
        let value_len = u32::from_le_bytes(fields[8..12].try_into().unwrap()) as usize;
        let name_start = position + 12;
        let Some(value) = content.get(name_start + name_len..name_start + name_len + value_len) else { break };
        found.push(Attribute { name: utf16(&content[name_start..name_start + name_len]), kind: field(6), value: value.to_vec(), language: field(0), stream: field(2) });
        position = name_start + name_len + value_len;
    }
    found
}

/// Valeur dans le type demandé ; `None` si elle ne s'y prête pas.
fn encode_value(kind: u16, text: &str, in_library: bool) -> Option<Vec<u8>> {
    let number = || -> Option<u64> {
        match text.trim() {
            "true" => Some(1),
            "false" => Some(0),
            other => other.parse().ok(),
        }
    };
    Some(match kind {
        0 => utf16z(text),
        2 if in_library => (u16::from(number()? != 0)).to_le_bytes().to_vec(),
        2 => (u32::from(number()? != 0)).to_le_bytes().to_vec(),
        3 => u32::try_from(number()?).ok()?.to_le_bytes().to_vec(),
        4 => number()?.to_le_bytes().to_vec(),
        5 => u16::try_from(number()?).ok()?.to_le_bytes().to_vec(),
        _ => return None,
    })
}

fn picture_value(picture: &crate::tags::Picture) -> Vec<u8> {
    let data = picture_bytes(&picture.data);
    let mut value = vec![picture.kind.code()];
    value.extend_from_slice(&(data.len() as u32).to_le_bytes());
    value.extend(utf16z(&crate::tags::id3::picture_mime(&picture.mime, data)));
    value.extend(utf16z(&picture.description));
    value.extend_from_slice(data);
    value
}

struct Built {
    content_description: Vec<u8>,
    extended: Vec<Attribute>,
    library: Vec<Attribute>,
}

/// Attributs à écrire : description du contenu, description étendue, Metadata Library.
fn build(tags: &Tags, old_cd: Option<&[u8]>, old: &[Attribute]) -> Built {
    let first = |key: &TagKey| tags.get(key).unwrap_or("");
    // Classement d'origine (cinquième chaîne).
    let rating = old_cd.and_then(|cd| {
        let lengths: Vec<usize> = (0..5).map(|index| cd.get(index * 2..index * 2 + 2).map_or(0, |bytes| usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))).collect();
        let start = 10 + lengths[..4].iter().sum::<usize>();
        cd.get(start..start + lengths[4]).map(<[u8]>::to_vec)
    });
    let strings = [utf16z(first(&TagKey::Title)), utf16z(first(&TagKey::Artist)), utf16z(first(&TagKey::Copyright)), utf16z(first(&TagKey::Comment)), rating.unwrap_or_default()];
    let mut content_description = Vec::new();
    for string in &strings {
        let len = if string.len() == 2 { 0 } else { string.len() }; // Chaîne vide : longueur nulle.
        content_description.extend_from_slice(&(len as u16).to_le_bytes());
    }
    for string in &strings {
        if string.len() != 2 {
            content_description.extend_from_slice(string);
        }
    }

    let (mut extended, mut library) = (Vec::new(), Vec::new());
    let mut push = |attribute: Attribute, extended_ok: bool| {
        let fits = attribute.value.len() <= usize::from(u16::MAX) && attribute.kind != 6;
        if extended_ok && fits && !extended.iter().any(|known: &Attribute| known.name.eq_ignore_ascii_case(&attribute.name)) {
            extended.push(attribute);
        } else {
            let mut attribute = attribute;
            if attribute.kind == 2 && attribute.value.len() == 4 {
                attribute.value.truncate(2); // Booléen sur 16 bits dans la Metadata Library.
            }
            library.push(attribute);
        }
    };
    let mut numbers_done = false;
    for item in tags.items() {
        let values: Vec<&str> = item.values.iter().map(String::as_str).filter(|value| !value.is_empty()).collect();
        if values.is_empty() {
            continue;
        }
        let key = &item.key;
        // Champs de la description du contenu : premières valeurs déjà écrites.
        let skip_first = matches!(key, TagKey::Title | TagKey::Artist | TagKey::Copyright | TagKey::Comment);
        let (name, values): (String, Vec<String>) = match key {
            TagKey::TrackNumber => ("WM/TrackNumber".into(), values.iter().map(|value| (*value).to_string()).collect()),
            TagKey::DiscNumber | TagKey::DiscTotal => {
                if numbers_done {
                    continue;
                }
                numbers_done = true;
                let value = match (tags.get(&TagKey::DiscNumber), tags.get(&TagKey::DiscTotal)) {
                    (Some(number), Some(total)) => format!("{number}/{total}"),
                    (Some(number), None) => number.to_string(),
                    (None, Some(total)) => format!("/{total}"),
                    (None, None) => continue,
                };
                ("WM/PartOfSet".into(), vec![value])
            }
            _ => (asf_attribute_name(key), values.iter().map(|value| (*value).to_string()).collect()),
        };
        for (index, value) in values.iter().enumerate() {
            if skip_first && index == 0 {
                continue;
            }
            // Type d'origine si la valeur s'y prête.
            let original = old.iter().find(|attribute| attribute.name.eq_ignore_ascii_case(&name) && attribute.stream == 0 && attribute.language == 0);
            let default_kind = if name.eq_ignore_ascii_case("WM/IsCompilation") { 2 } else { 0 };
            let kind = original.map_or(default_kind, |attribute| attribute.kind);
            let (kind, encoded) = match encode_value(kind, value, false) {
                Some(encoded) => (kind, encoded),
                None => (0, utf16z(value)),
            };
            push(Attribute { name: name.clone(), kind, value: encoded, language: 0, stream: 0 }, !skip_first && index == 0);
        }
    }
    for picture in &tags.pictures {
        push(Attribute { name: "WM/Picture".into(), kind: 1, value: picture_value(picture), language: 0, stream: 0 }, true);
    }
    // Recopiés : propres à un flux ou une langue, ou que la lecture ne représente pas.
    for attribute in old {
        let unrepresented = !attribute.name.eq_ignore_ascii_case("WM/Picture") && value_text(attribute.kind, &attribute.value).is_none();
        if attribute.stream != 0 || attribute.language != 0 || unrepresented {
            library.push(attribute.clone());
        }
    }
    Built { content_description, extended, library }
}

fn extended_object(attributes: &[Attribute]) -> Vec<u8> {
    let mut content = (attributes.len() as u16).to_le_bytes().to_vec();
    for attribute in attributes {
        let name = utf16z(&attribute.name);
        content.extend_from_slice(&(name.len() as u16).to_le_bytes());
        content.extend(name);
        content.extend_from_slice(&attribute.kind.to_le_bytes());
        content.extend_from_slice(&(attribute.value.len() as u16).to_le_bytes());
        content.extend_from_slice(&attribute.value);
    }
    object(&EXTENDED_CONTENT_DESCRIPTION, &content)
}

fn library_object(records: &[Attribute]) -> Vec<u8> {
    let mut content = (records.len() as u16).to_le_bytes().to_vec();
    for record in records {
        let name = utf16z(&record.name);
        content.extend_from_slice(&record.language.to_le_bytes());
        content.extend_from_slice(&record.stream.to_le_bytes());
        content.extend_from_slice(&(name.len() as u16).to_le_bytes());
        content.extend_from_slice(&record.kind.to_le_bytes());
        content.extend_from_slice(&(record.value.len() as u32).to_le_bytes());
        content.extend(name);
        content.extend_from_slice(&record.value);
    }
    object(&METADATA_LIBRARY, &content)
}

/// Extension d'en-tête reconstruite (`None` : rien à y mettre et aucune d'origine).
fn header_extension(old: Option<&[u8]>, library: &[Attribute]) -> Option<Vec<u8>> {
    let mut children = Vec::new();
    if let Some(old) = old {
        // Champ réservé (GUID et mot) et taille des données, puis les objets.
        for (guid, bytes) in objects(old.get(22..).unwrap_or(&[])) {
            if guid != METADATA && guid != METADATA_LIBRARY && guid != PADDING {
                children.extend_from_slice(bytes);
            }
        }
    } else if library.is_empty() {
        return None;
    }
    if !library.is_empty() {
        children.extend(library_object(library));
    }
    let mut content = HEADER_EXTENSION_RESERVED.to_vec();
    content.extend_from_slice(&6u16.to_le_bytes());
    content.extend_from_slice(&(children.len() as u32).to_le_bytes());
    content.extend(children);
    Some(object(&HEADER_EXTENSION, &content))
}

/// Objet d'en-tête complet avec `padding` octets d'objet Padding (0 : aucun).
fn header_object(children: &[Vec<u8>], reserved: [u8; 2], padding: usize) -> Vec<u8> {
    let mut content = ((children.len() + usize::from(padding > 0)) as u32).to_le_bytes().to_vec();
    content.extend_from_slice(&reserved);
    for child in children {
        content.extend_from_slice(child);
    }
    if padding > 0 {
        content.extend(object(&PADDING, &vec![0; padding - 24]));
    }
    object(&HEADER_OBJECT, &content)
}

pub(crate) fn write_asf_tags(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let head = read_range(&mut file, 0, 30.min(len))?;
    if head.len() < 30 || head[..16] != HEADER_OBJECT {
        return Err(invalid("En-tête ASF absent"));
    }
    let header_len = u64::from_le_bytes(head[16..24].try_into().unwrap());
    if header_len > MAX_HEADER || header_len > len {
        return Err(invalid("En-tête ASF incohérent"));
    }
    let header = read_range(&mut file, 0, header_len)?;
    drop(file);
    let reserved = [header[28], header[29]];
    let children = objects(&header[30..]);

    let old_cd = children.iter().find(|(guid, _)| *guid == CONTENT_DESCRIPTION).map(|(_, bytes)| &bytes[24..]);
    let old_extension = children.iter().find(|(guid, _)| *guid == HEADER_EXTENSION).map(|(_, bytes)| &bytes[24..]);
    let mut old: Vec<Attribute> = children.iter().filter(|(guid, _)| *guid == EXTENDED_CONTENT_DESCRIPTION).flat_map(|(_, bytes)| extended_attributes(&bytes[24..])).collect();
    if let Some(extension) = old_extension {
        for (guid, bytes) in objects(extension.get(22..).unwrap_or(&[])) {
            if guid == METADATA || guid == METADATA_LIBRARY {
                old.extend(library_records(&bytes[24..]));
            }
        }
    }
    let built = build(tags, old_cd, &old);

    // Enfants dans leur ordre, objets de tags remplacés ou ajoutés après File Properties.
    let mut new_children: Vec<Vec<u8>> = Vec::new();
    let (mut cd_done, mut extended_done, mut extension_done) = (false, false, false);
    let content_description = object(&CONTENT_DESCRIPTION, &built.content_description);
    let extended = extended_object(&built.extended);
    let extension = header_extension(old_extension, &built.library);
    for (guid, bytes) in &children {
        match *guid {
            guid if guid == CONTENT_DESCRIPTION => {
                if !cd_done {
                    new_children.push(content_description.clone());
                    cd_done = true;
                }
            }
            guid if guid == EXTENDED_CONTENT_DESCRIPTION => {
                if !extended_done {
                    new_children.push(extended.clone());
                    extended_done = true;
                }
            }
            guid if guid == HEADER_EXTENSION => {
                if let (Some(extension), false) = (&extension, extension_done) {
                    new_children.push(extension.clone());
                    extension_done = true;
                }
            }
            guid if guid == PADDING => {}
            _ => {
                new_children.push(bytes.to_vec());
                if *guid == FILE_PROPERTIES {
                    for (done, object) in [(&mut cd_done, &content_description), (&mut extended_done, &extended)] {
                        if !children.iter().any(|(other, _)| *other == object[..16]) {
                            new_children.push(object.clone());
                            *done = true;
                        }
                    }
                }
            }
        }
    }
    if let (Some(extension), false) = (&extension, extension_done) {
        new_children.push(extension.clone());
    }

    let core = header_object(&new_children, reserved, 0).len() as u64;
    if !options.force_rewrite && (core == header_len || core + 24 <= header_len) {
        let new_header = header_object(&new_children, reserved, (header_len - core) as usize);
        patch_in_place(path, &[(0, new_header)])?;
        return Ok(WriteOutcome::InPlace);
    }
    let mut new_header = header_object(&new_children, reserved, options.padding.max(24));
    let new_len = new_header.len() as u64 + len - header_len;
    // Taille du fichier dans File Properties (après le GUID de fichier).
    let mut position = 30;
    while position + 24 <= new_header.len() {
        let size = u64::from_le_bytes(new_header[position + 16..position + 24].try_into().unwrap()) as usize;
        if new_header[position..position + 16] == FILE_PROPERTIES && size >= 48 {
            new_header[position + 40..position + 48].copy_from_slice(&new_len.to_le_bytes());
            break;
        }
        position += size.max(24);
    }
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        output.write_all(&new_header)?;
        copy_range(original, header_len, len - header_len, output)
    })?;
    Ok(WriteOutcome::Rewritten)
}
