//! Lecture d'un tag ID3v2 (versions 2.2, 2.3 et 2.4) : en-tête, en-tête étendu,
//! désynchronisation (du tag entier ou par frame), frames texte, commentaires, paroles,
//! identifiants, rôles et images. Les frames compressées ou chiffrées sont ignorées.

use super::super::tag_keys::{ID3V1_GENRES, id3v2_frame_key, id3v2_txxx_key, id3v22_to_id3v23, involvement_key};
use super::super::tag_model::{POPM_PREFIX, Picture, PictureData, PictureKind, TagKey, Tags, clean_mime};
use std::io::{self, Read, Seek, SeekFrom};

pub(crate) const HEADER_LEN: usize = 10;

/// Taille 28 bits « synchsafe » (7 bits utiles par octet).
pub(crate) fn synchsafe(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |value, &byte| (value << 7) | u32::from(byte & 0x7F))
}

/// Retire la désynchronisation : `FF 00` → `FF`.
pub(super) fn unsynchronise(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut previous_ff = false;
    for &byte in data {
        if !(previous_ff && byte == 0) {
            out.push(byte);
        }
        previous_ff = byte == 0xFF;
    }
    out
}

/// Texte selon l'encodage ID3 (0 : ISO-8859-1, 1 : UTF-16 avec BOM, 2 : UTF-16BE,
/// 3 : UTF-8).
pub(super) fn decode(encoding: u8, bytes: &[u8]) -> String {
    match encoding {
        1 | 2 => {
            let (mut big_endian, mut body) = (encoding == 2, bytes);
            if body.len() >= 2 {
                match (body[0], body[1]) {
                    (0xFF, 0xFE) => {
                        big_endian = false;
                        body = &body[2..];
                    }
                    (0xFE, 0xFF) => {
                        big_endian = true;
                        body = &body[2..];
                    }
                    _ => {}
                }
            }
            let units = body.as_chunks::<2>().0.iter().map(|&pair| if big_endian { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) });
            char::decode_utf16(units).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
        }
        3 => String::from_utf8_lossy(bytes).into_owned(),
        _ => bytes.iter().map(|&byte| char::from(byte)).collect(),
    }
}

/// Découpe sur les terminateurs de l'encodage (deux octets nuls alignés en UTF-16).
fn split_terminated(encoding: u8, bytes: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    if matches!(encoding, 1 | 2) {
        let mut start = 0;
        let mut i = 0;
        while i + 1 < bytes.len() {
            if bytes[i] == 0 && bytes[i + 1] == 0 {
                parts.push(&bytes[start..i]);
                start = i + 2;
            }
            i += 2;
        }
        parts.push(&bytes[start.min(bytes.len())..]);
    } else {
        parts.extend(bytes.split(|&byte| byte == 0));
    }
    parts
}

/// Premier texte terminé et le reste.
pub(super) fn take_terminated(encoding: u8, bytes: &[u8]) -> (String, &[u8]) {
    if matches!(encoding, 1 | 2) {
        let mut i = 0;
        while i + 1 < bytes.len() {
            if bytes[i] == 0 && bytes[i + 1] == 0 {
                return (decode(encoding, &bytes[..i]), &bytes[i + 2..]);
            }
            i += 2;
        }
        (decode(encoding, bytes), &[])
    } else {
        match bytes.iter().position(|&byte| byte == 0) {
            Some(end) => (decode(encoding, &bytes[..end]), &bytes[end + 1..]),
            None => (decode(encoding, bytes), &[]),
        }
    }
}

/// Valeurs d'une frame texte (séparées par des octets nuls en 2.4), sans les vides finales.
pub(super) fn text_values(data: &[u8]) -> (u8, Vec<String>) {
    let Some((&encoding, body)) = data.split_first() else { return (0, Vec::new()) };
    let mut values: Vec<String> = split_terminated(encoding, body).into_iter().map(|part| decode(encoding, part)).collect();
    while values.last().is_some_and(String::is_empty) {
        values.pop();
    }
    (encoding, values)
}

/// Genre : références numériques `(17)`, `17`, `RX` (remix), `CR` (reprise).
fn genre_names(value: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = value.trim();
    while let Some(inner) = rest.strip_prefix('(') {
        if inner.starts_with('(') {
            break; // « (( » : parenthèse littérale.
        }
        let Some(end) = inner.find(')') else { break };
        let code = &inner[..end];
        match code {
            "RX" => names.push("Remix".to_string()),
            "CR" => names.push("Cover".to_string()),
            _ => {
                if let Some(name) = code.parse::<usize>().ok().and_then(|index| ID3V1_GENRES.get(index)) {
                    names.push((*name).to_string());
                }
            }
        }
        rest = &inner[end + 1..];
    }
    let rest = rest.strip_prefix('(').unwrap_or(rest);
    if !rest.is_empty() {
        // Un texte qui suit les références les remplace (il les précise).
        names.clear();
        match rest.parse::<usize>().ok().and_then(|index| ID3V1_GENRES.get(index)) {
            Some(name) => names.push((*name).to_string()),
            None => names.push(rest.to_string()),
        }
    }
    names
}

/// Numéro et total (`3/12`).
fn add_numbered(tags: &mut Tags, number: TagKey, total: TagKey, value: &str) {
    match value.split_once('/') {
        Some((head, tail)) => {
            if !head.trim().is_empty() {
                tags.add(number, head.trim());
            }
            if !tail.trim().is_empty() && tags.get(&total).is_none() {
                tags.add(total, tail.trim());
            }
        }
        None => tags.add(number, value.trim()),
    }
}

/// Date complète rangée dans `TDAT` : « 2019-08-23 », « 23/08/2019 » ou « 23.08.2019 »,
/// rendue en « AAAA-MM-JJ » ; `None` pour un `TDAT` normal (JJMM).
fn full_date(text: &str) -> Option<String> {
    let digits = |part: &[u8], len: usize| part.len() == len && part.iter().all(u8::is_ascii_digit);
    let year_ok = |year: &[u8]| digits(year, 4) && year[0] != b'0';
    let bytes = text.as_bytes();
    if bytes.len() > 5 && year_ok(&bytes[..4]) && bytes[4] == b'-' {
        return Some(text.to_string());
    }
    let parts: Vec<&[u8]> = bytes.split(|&byte| byte == b'/' || byte == b'.').collect();
    if let [day, month, year] = parts.as_slice()
        && digits(day, 2)
        && digits(month, 2)
        && year_ok(year)
    {
        let text = |part: &[u8]| String::from_utf8_lossy(part).into_owned();
        return Some(format!("{}-{}-{}", text(year), text(month), text(day)));
    }
    None
}

/// Champs de date d'ID3v2.3 réunis à la fin.
#[derive(Default)]
struct LegacyDate {
    year: Option<String>,
    day_month: Option<String>,
}

/// Frames d'un tag en mémoire, passées à `visit`. Faux si l'en-tête est invalide.
fn walk_bytes(bytes: &[u8], offset: u64, visit: &mut dyn FnMut(&Frame)) -> bool {
    let Some(header) = Id3v2Header::parse(bytes) else { return false };
    let end = (HEADER_LEN + header.size).min(bytes.len());
    let owned;
    let body = if header.tag_unsync() && header.version < 4 {
        owned = unsynchronise(&bytes[HEADER_LEN..end]);
        owned.as_slice()
    } else {
        &bytes[HEADER_LEN..end]
    };
    let mut read = |position: usize, len: usize| body.get(position..position.checked_add(len)?).map(<[u8]>::to_vec);
    walk_body(&header, body.len(), offset + HEADER_LEN as u64, &mut read, visit);
    true
}

/// Tags tirés des frames, une à une.
#[derive(Default)]
struct TagsReader {
    tags: Tags,
    date: LegacyDate,
}

impl TagsReader {
    fn frame(&mut self, frame: &Frame) {
        read_frame(&mut self.tags, &mut self.date, frame);
    }

    /// Date d'ID3v2.3 (`TYER` + `TDAT`) ajoutée si le tag n'en a pas d'autre. Un `TDAT`
    /// qui contient une date complète (« 2019-08-23 ») la donne, année comprise.
    fn finish(mut self) -> Tags {
        let day_month = self.date.day_month.as_deref().map(str::trim);
        let full = day_month.and_then(full_date).filter(|date| self.date.year.as_deref().is_none_or(|year| date.starts_with(year.trim())));
        let value = match (full, self.date.year) {
            (Some(date), _) => Some(date),
            (None, Some(year)) => Some(match day_month.filter(|value| value.len() == 4 && value.bytes().all(|byte| byte.is_ascii_digit())) {
                Some(day_month) => format!("{year}-{}-{}", &day_month[2..], &day_month[..2]),
                None => year,
            }),
            (None, None) => None,
        };
        if let Some(value) = value
            && self.tags.get(&TagKey::Date).is_none()
        {
            self.tags.add(TagKey::Date, value);
        }
        self.tags
    }
}

/// Lit un tag ID3v2 à la position courante de `source`, sans charger les images (sauf
/// désynchronisation du tag entier, qui oblige à tout lire). `None` sans tag valide ; la
/// source est alors laissée où elle était.
pub fn read_id3v2(source: &mut (impl Read + Seek)) -> io::Result<Option<Tags>> {
    let mut reader = TagsReader::default();
    let found = walk_id3v2(source, &mut |frame| reader.frame(frame))?;
    Ok(found.then(|| reader.finish()))
}

/// Frames brutes (identifiant 2.3, données, version) du tag ID3v2 à la position courante.
/// Faux sans tag valide ; la source est alors laissée où elle était.
pub(crate) fn visit_id3v2_frames(source: &mut (impl Read + Seek), visit: &mut dyn FnMut(&str, &[u8], u8)) -> io::Result<bool> {
    walk_id3v2(source, &mut |frame| visit(frame.id, frame.data, frame.version))
}

/// Parcourt le tag ID3v2 à la position courante ; la source est laissée après lui.
fn walk_id3v2(source: &mut (impl Read + Seek), visit: &mut dyn FnMut(&Frame)) -> io::Result<bool> {
    let offset = source.stream_position()?;
    let mut head = [0u8; HEADER_LEN];
    if read_up_to(source, &mut head)? < HEADER_LEN {
        source.seek(SeekFrom::Start(offset))?;
        return Ok(false);
    }
    let Some(header) = Id3v2Header::parse(&head) else {
        source.seek(SeekFrom::Start(offset))?;
        return Ok(false);
    };
    if header.tag_unsync() && header.version < 4 {
        let mut bytes = head.to_vec();
        bytes.resize(HEADER_LEN + header.size, 0);
        let read = read_up_to(source, &mut bytes[HEADER_LEN..])?;
        bytes.truncate(HEADER_LEN + read);
        return Ok(walk_bytes(&bytes, offset, visit));
    }
    let body_offset = offset + HEADER_LEN as u64;
    let file_end = source.seek(SeekFrom::End(0))?;
    let body_len = header.size.min(file_end.saturating_sub(body_offset) as usize);
    let mut failed = None;
    let mut read = |position: usize, len: usize| -> Option<Vec<u8>> {
        if position.checked_add(len)? > body_len {
            return None;
        }
        let mut buffer = vec![0u8; len];
        match source.seek(SeekFrom::Start(body_offset + position as u64)).and_then(|_| source.read_exact(&mut buffer)) {
            Ok(()) => Some(buffer),
            Err(error) => {
                failed.get_or_insert(error);
                None
            }
        }
    };
    walk_body(&header, body_len, body_offset, &mut read, visit);
    if let Some(error) = failed {
        return Err(error);
    }
    let footer = if header.flags & 0x10 != 0 { HEADER_LEN as u64 } else { 0 };
    source.seek(SeekFrom::Start(body_offset + header.size as u64 + footer))?;
    Ok(true)
}

fn read_up_to(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// En-tête de 10 octets.
pub(crate) struct Id3v2Header {
    pub version: u8,
    pub flags: u8,
    /// Taille du corps (sans l'en-tête ni le pied).
    pub size: usize,
}

impl Id3v2Header {
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER_LEN || &bytes[..3] != b"ID3" || !(2..=4).contains(&bytes[3]) || bytes[4] == 0xFF {
            return None;
        }
        if bytes[6..10].iter().any(|&byte| byte & 0x80 != 0) {
            return None;
        }
        Some(Self { version: bytes[3], flags: bytes[5], size: synchsafe(&bytes[6..10]) as usize })
    }

    fn tag_unsync(&self) -> bool {
        self.flags & 0x80 != 0
    }
}

/// Longueur lue au plus pour l'en-tête d'une image (MIME, type, description).
const PICTURE_PREFIX: usize = 4096;
/// Frames plus grandes ignorées (hors images).
const MAX_FRAME: usize = 16 << 20;

fn is_frame_id(id: &[u8]) -> bool {
    id.iter().all(|&byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// Lecture d'une plage du corps (positions relatives au corps).
pub(super) type BodyReader<'a> = dyn FnMut(usize, usize) -> Option<Vec<u8>> + 'a;

/// Parcours des frames du corps.
fn walk_body(header: &Id3v2Header, body_len: usize, body_offset: u64, read: &mut BodyReader, visit: &mut dyn FnMut(&Frame)) {
    let version = header.version;
    let contiguous = !(header.tag_unsync() && version < 4);
    let mut position = 0usize;
    if header.flags & 0x40 != 0 && version >= 3 {
        let Some(ext) = read(0, 4) else { return };
        position = if version == 3 { 4 + u32::from_be_bytes(ext[..4].try_into().unwrap()) as usize } else { synchsafe(&ext) as usize };
    }
    let (id_len, header_len) = if version == 2 { (3, 6) } else { (4, 10) };
    while position + header_len <= body_len {
        let Some(frame_header) = read(position, header_len) else { break };
        if frame_header[0] == 0 {
            break; // Remplissage.
        }
        // Identifiant invalide (frame précédente mal mesurée par son logiciel) : sautée
        // d'après sa taille, comme le fait FFmpeg, si elle reste dans le tag.
        let valid_id = is_frame_id(&frame_header[..id_len]);
        let frame_size = match version {
            2 => (usize::from(frame_header[3]) << 16) | (usize::from(frame_header[4]) << 8) | usize::from(frame_header[5]),
            3 => u32::from_be_bytes(frame_header[4..8].try_into().unwrap()) as usize,
            _ => frame_size_v24(position, body_len, &frame_header[4..8], read),
        };
        let data_start = position + header_len;
        let Some(data_end) = data_start.checked_add(frame_size).filter(|&end| end <= body_len) else { break };
        position = data_end;
        if !valid_id {
            continue;
        }
        let frame_flags = if version == 2 { 0 } else { u16::from_be_bytes([frame_header[8], frame_header[9]]) };
        let id = std::str::from_utf8(&frame_header[..id_len]).unwrap_or("");
        let id = if version == 2 { id3v22_to_id3v23(id) } else { id.to_string() };
        // Drapeaux de format : 2.3 (compression 0x80, chiffrement 0x40, groupe 0x20),
        // 2.4 (groupe 0x40, compression 0x08, chiffrement 0x04, désynchronisation 0x02,
        // longueur 0x01).
        let format = frame_flags & 0xFF;
        let (compressed, encrypted, grouped) = match version {
            3 => (format & 0x80 != 0, format & 0x40 != 0, format & 0x20 != 0),
            4 => (format & 0x08 != 0, format & 0x04 != 0, format & 0x40 != 0),
            _ => (false, false, false),
        };
        if compressed || encrypted {
            continue;
        }
        let mut skip = usize::from(grouped);
        let unsync = version == 4 && (format & 0x02 != 0 || header.tag_unsync());
        if version == 4 && format & 0x01 != 0 {
            skip += 4;
        }
        let Some(full_len) = frame_size.checked_sub(skip) else { continue };
        let picture = id == "APIC" && !unsync && contiguous;
        let wanted = if picture { full_len.min(PICTURE_PREFIX) } else { full_len };
        if !picture && wanted > MAX_FRAME {
            continue;
        }
        let Some(mut data) = read(data_start + skip, wanted) else { break };
        if unsync {
            data = unsynchronise(&data);
        }
        let data_offset = body_offset + (data_start + skip) as u64;
        let full_len = if picture { full_len } else { data.len() };
        let frame = Frame { id: &id, data: &data, full_len, offset: data_offset, contiguous: contiguous && !unsync, version };
        visit(&frame);
    }
}

/// Taille d'une frame 2.4 : synchsafe en principe, mais certains logiciels (anciens iTunes)
/// écrivent un entier ordinaire ; on garde celle qui mène à une frame valide.
pub(super) fn frame_size_v24(position: usize, body_len: usize, field: &[u8], read: &mut BodyReader) -> usize {
    let plain = u32::from_be_bytes(field.try_into().unwrap()) as usize;
    if field.iter().any(|&byte| byte & 0x80 != 0) {
        return plain;
    }
    let safe = synchsafe(field) as usize;
    if safe == plain {
        return safe;
    }
    let mut valid_at = |size: usize| {
        let next = position + 10 + size;
        if next >= body_len {
            return next == body_len;
        }
        read(next, 4.min(body_len - next)).is_some_and(|id| id[0] == 0 || (id.len() == 4 && is_frame_id(&id)))
    };
    if !valid_at(safe) && valid_at(plain) { plain } else { safe }
}

/// Frame à interpréter : identifiant (2.3), données (éventuellement le seul début d'une
/// image), longueur réelle, position dans le fichier, données contiguës dans le fichier.
struct Frame<'a> {
    id: &'a str,
    data: &'a [u8],
    full_len: usize,
    offset: u64,
    contiguous: bool,
    version: u8,
}

fn read_frame(tags: &mut Tags, date: &mut LegacyDate, frame: &Frame) {
    let (id, data, offset, contiguous, version) = (frame.id, frame.data, frame.offset, frame.contiguous, frame.version);
    match id {
        "TXXX" => {
            let Some((&encoding, body)) = data.split_first() else { return };
            let (description, rest) = take_terminated(encoding, body);
            let key = id3v2_txxx_key(&description);
            for part in split_terminated(encoding, rest) {
                let value = decode(encoding, part);
                if !value.is_empty() {
                    tags.add(key.clone(), value);
                }
            }
        }
        "COMM" | "USLT" => {
            let Some((&encoding, body)) = data.split_first() else { return };
            let body = body.get(3..).unwrap_or(&[]); // Langue.
            let (description, text) = take_terminated(encoding, body);
            let mut text = decode(encoding, text);
            while text.ends_with('\0') {
                text.pop();
            }
            let key = match (id, description.as_str()) {
                ("USLT", _) => TagKey::Lyrics,
                (_, "") | (_, "comment") | (_, "Comment") => TagKey::Comment,
                _ => TagKey::Native(format!("COMM:{description}")),
            };
            if !text.is_empty() {
                tags.add(key, text);
            }
        }
        // Note : adresse du logiciel, note de 0 à 255 (0 : aucune), compteur ignoré.
        "POPM" => {
            let Some(end) = data.iter().position(|&byte| byte == 0) else { return };
            if let Some(&rating) = data.get(end + 1).filter(|&&rating| rating > 0) {
                let email = decode(0, &data[..end]);
                tags.add(TagKey::Native(format!("{POPM_PREFIX}{email}")), rating.to_string());
            }
        }
        "UFID" => {
            let Some(end) = data.iter().position(|&byte| byte == 0) else { return };
            if &data[..end] == b"http://musicbrainz.org" {
                tags.add(TagKey::MusicBrainzTrackId, String::from_utf8_lossy(&data[end + 1..]).into_owned());
            }
        }
        "APIC" => {
            let Some((&encoding, body)) = data.split_first() else { return };
            let (mime, rest) = if version == 2 {
                let (format, rest) = body.split_at(body.len().min(3));
                (clean_mime(&String::from_utf8_lossy(format)), rest)
            } else {
                let end = body.iter().position(|&byte| byte == 0).unwrap_or(body.len());
                (clean_mime(&String::from_utf8_lossy(&body[..end])), body.get(end + 1..).unwrap_or(&[]))
            };
            let Some((&kind, rest)) = rest.split_first() else { return };
            let (description, image) = take_terminated(encoding, rest);
            let header_len = data.len() - image.len();
            let image_offset = offset + header_len as u64;
            let image_len = frame.full_len.saturating_sub(header_len) as u64;
            let data = if contiguous { PictureData::Deferred { offset: image_offset, len: image_len } } else { PictureData::Loaded(image.to_vec()) };
            tags.pictures.push(Picture { kind: PictureKind::from_code(u32::from(kind)), mime, description, data });
        }
        "TIPL" | "IPLS" | "TMCL" => {
            let (_, values) = text_values(data);
            for pair in values.chunks(2) {
                let (role, name) = (pair[0].as_str(), pair.get(1).map_or("", String::as_str));
                if name.is_empty() {
                    continue;
                }
                if id == "TMCL" {
                    tags.add(TagKey::Performer, format!("{name} ({role})"));
                } else if let Some(key) = involvement_key(role) {
                    tags.add(key, name);
                } else {
                    tags.add(TagKey::Native(format!("{id}:{role}")), name);
                }
            }
        }
        "TYER" => date.year = text_values(data).1.into_iter().next(),
        "TDAT" => date.day_month = text_values(data).1.into_iter().next(),
        "TIME" | "TRDA" | "TSIZ" => {}
        // Frames texte, et les frames iTunes de regroupement et de mouvement.
        _ if id.starts_with('T') || matches!(id, "GRP1" | "MVNM" | "MVIN") => {
            let (_, values) = text_values(data);
            for value in values {
                match id {
                    "TRCK" => add_numbered(tags, TagKey::TrackNumber, TagKey::TrackTotal, &value),
                    "TPOS" => add_numbered(tags, TagKey::DiscNumber, TagKey::DiscTotal, &value),
                    "MVIN" => add_numbered(tags, TagKey::MovementNumber, TagKey::MovementTotal, &value),
                    "TCON" => {
                        for name in genre_names(&value) {
                            tags.add(TagKey::Genre, name);
                        }
                    }
                    _ => tags.add(id3v2_frame_key(id), value),
                }
            }
        }
        _ if id.starts_with('W') => {
            let value = if id == "WXXX" {
                let Some((&encoding, body)) = data.split_first() else { return };
                let (description, url) = take_terminated(encoding, body);
                let url = String::from_utf8_lossy(url).trim_end_matches('\0').to_string();
                if !url.is_empty() {
                    tags.add(TagKey::Native(format!("WXXX:{description}")), url);
                }
                return;
            } else {
                String::from_utf8_lossy(data).trim_end_matches('\0').to_string()
            };
            if !value.is_empty() {
                tags.add(TagKey::Native(id.to_string()), value);
            }
        }
        _ => {}
    }
}
