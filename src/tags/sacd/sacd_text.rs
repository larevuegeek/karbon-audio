//! Textes d'un SACD (Scarlet Book). TOC maître (secteur 510) : taille et rang du coffret,
//! numéro de catalogue, genres, date du disque, et jusqu'à 8 canaux de texte (langue et jeu
//! de caractères). Secteurs 511 à 518 (`SACDText`, un par canal) : positions sur 16 bits,
//! depuis le début du secteur, des titre, artiste, éditeur et copyright de l'album puis du
//! disque. TOC de zone : secteur `SACDTTxt` par canal, position du texte de chaque piste
//! (depuis ce secteur) ; chaque texte compte ses éléments (type, octet de remplissage,
//! chaîne terminée par un zéro, puis remplissage nul).
//!
//! Les jeux 1 (ISO 646), 2 et 7 (ISO 8859-1) sont lus en Latin-1 ; un canal latin est
//! préféré. Les autres (Shift-JIS, KSC 5601, GB 2312, Big5) sont lus comme de l'UTF-8.

use crate::decoder::TrackArea;
use crate::source::format::sacd::{MASTER_TOC_SECTOR, SECTOR_BYTES};
use crate::tags::tag_model::{TagKey, Tags};
use std::io::{self, Read, Seek, SeekFrom};

/// Copie de secours du TOC maître.
const MASTER_TOC_COPY: u64 = 520;
/// Secteurs de TOC de zone lus au plus.
const MAX_AREA_TOC: u64 = 64;

/// Genres généraux (table 1 du Scarlet Book, reprise de CD-Text).
const GENRES: [&str; 30] = [
    "", "", "Adult Contemporary", "Alternative Rock", "Children's Music", "Classical", "Contemporary Christian", "Country", "Dance", "Easy Listening",
    "Erotic", "Folk", "Gospel", "Hip Hop", "Jazz", "Latin", "Musical", "New Age", "Opera", "Operetta", "Pop Music", "Rap", "Reggae", "Rock Music",
    "Rhythm & Blues", "Sound Effects", "Soundtrack", "Spoken Word", "World Music", "Blues",
];

fn read_sectors(source: &mut (impl Read + Seek), first: u64, count: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = vec![0u8; (count * SECTOR_BYTES) as usize];
    source.seek(SeekFrom::Start(first * SECTOR_BYTES))?;
    Ok(source.read_exact(&mut bytes).is_ok().then_some(bytes))
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    bytes.get(offset..offset + 2).map_or(0, |pair| u16::from_be_bytes([pair[0], pair[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    bytes.get(offset..offset + 4).map_or(0, |word| u32::from_be_bytes(word.try_into().unwrap()))
}

/// Canal de texte à lire : le premier en jeu latin, sinon le premier. `locales` : entrées
/// de 4 octets (langue sur 2, jeu de caractères, réservé).
fn pick_channel(count: u8, locales: &[u8]) -> (usize, u8) {
    let charsets: Vec<u8> = (0..usize::from(count.clamp(1, 8))).map(|index| locales.get(index * 4 + 2).copied().unwrap_or(0)).collect();
    charsets.iter().position(|charset| matches!(charset, 1 | 2 | 7)).map_or((0, charsets[0]), |index| (index, charsets[index]))
}

/// Chaîne terminée par un zéro à `position`.
fn text_at(bytes: &[u8], position: usize, charset: u8) -> Option<String> {
    let rest = bytes.get(position..)?;
    let raw = &rest[..rest.iter().position(|&byte| byte == 0).unwrap_or(rest.len())];
    let text = if matches!(charset, 1 | 2 | 7) { raw.iter().map(|&byte| char::from(byte)).collect() } else { String::from_utf8_lossy(raw).into_owned() };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Tags de l'album ; avec `track`, ceux de la piste (zone, numéro à partir de 1) en plus,
/// ou une erreur si le disque n'a pas cette piste.
pub(crate) fn read_sacd_tags(source: &mut (impl Read + Seek), track: Option<(TrackArea, u16)>) -> io::Result<Tags> {
    let mut tags = Tags::default();
    let master = match read_sectors(source, MASTER_TOC_SECTOR, 1)? {
        Some(master) if master.starts_with(b"SACDMTOC") => master,
        _ => match read_sectors(source, MASTER_TOC_COPY, 1)? {
            Some(master) if master.starts_with(b"SACDMTOC") => master,
            _ => return Ok(tags),
        },
    };

    // Champs de la piste d'abord : ils l'emportent sur ceux de l'album.
    if let Some((area, number)) = track
        && !read_track_text(source, &master, area, number, &mut tags)?
    {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Piste absente du SACD"));
    }

    let (channel, charset) = pick_channel(master[0x80], &master[0x88..0xA8]);
    if let Some(text) = read_sectors(source, MASTER_TOC_SECTOR + 1 + channel as u64, 1)?.filter(|text| text.starts_with(b"SACDText")) {
        // Champs de l'album, à défaut ceux du disque (16 octets plus loin).
        let field = |offset: usize| {
            [offset, offset + 0x10].into_iter().find_map(|offset| match u16_at(&text, offset) {
                0 => None,
                position => text_at(&text, usize::from(position), charset),
            })
        };
        for (offset, key) in [(0x10, TagKey::Album), (0x12, TagKey::AlbumArtist), (0x14, TagKey::Label), (0x16, TagKey::Copyright)] {
            if let Some(value) = field(offset)
                && tags.get(&key).is_none()
            {
                tags.add(key, value);
            }
        }
    }
    if tags.get(&TagKey::Artist).is_none() {
        let artists = tags.get_all(&TagKey::AlbumArtist).to_vec();
        tags.set_all(TagKey::Artist, artists);
    }

    let (set_size, sequence) = (u16_at(&master, 0x10), u16_at(&master, 0x12));
    if sequence > 0 {
        tags.add(TagKey::DiscNumber, sequence.to_string());
        if set_size >= sequence {
            tags.add(TagKey::DiscTotal, set_size.to_string());
        }
    }
    if let Some(catalog) = text_at(&master[..0x28], 0x18, 1) {
        tags.add(TagKey::CatalogNumber, catalog);
    }
    for entry in master[0x28..0x38].chunks(4) {
        if entry[0] == 1
            && let Some(genre) = GENRES.get(usize::from(entry[3])).filter(|genre| !genre.is_empty())
        {
            tags.add(TagKey::Genre, *genre);
        }
    }
    let (year, month, day) = (u16_at(&master, 0x78), master[0x7A], master[0x7B]);
    if year > 0 {
        let date = match (month, day) {
            (1..=12, 1..=31) => format!("{year:04}-{month:02}-{day:02}"),
            (1..=12, _) => format!("{year:04}-{month:02}"),
            _ => format!("{year:04}"),
        };
        tags.add(TagKey::Date, date);
    }
    Ok(tags)
}

/// Titre, interprète, auteurs… d'une piste, et son numéro sur le nombre de pistes de la
/// zone ; faux si la zone ou la piste n'existe pas.
fn read_track_text(source: &mut (impl Read + Seek), master: &[u8], area: TrackArea, number: u16, tags: &mut Tags) -> io::Result<bool> {
    let (first, length, id) = match area {
        TrackArea::Multichannel => (u32_at(master, 0x48), u16_at(master, 0x56), b"MULCHTOC"),
        _ => (u32_at(master, 0x40), u16_at(master, 0x54), b"TWOCHTOC"),
    };
    if first == 0 || length == 0 {
        return Ok(false);
    }
    let Some(toc) = read_sectors(source, u64::from(first), u64::from(length).min(MAX_AREA_TOC))? else { return Ok(false) };
    if !toc.starts_with(id) {
        return Ok(false);
    }
    let count = u16::from(toc[0x45]);
    if number == 0 || number > count {
        return Ok(false);
    }
    tags.add(TagKey::TrackNumber, number.to_string());
    tags.add(TagKey::TrackTotal, count.to_string());

    let (channel, charset) = pick_channel(toc[0x50], &toc[0x58..0x80]);
    let sector = SECTOR_BYTES as usize;
    let Some(text_sector) = toc.chunks(sector).enumerate().filter(|(_, bytes)| bytes.starts_with(b"SACDTTxt")).nth(channel).map(|(index, _)| index * sector) else {
        return Ok(true);
    };
    let position = usize::from(u16_at(&toc, text_sector + 8 + 2 * usize::from(number - 1)));
    if position == 0 {
        return Ok(true);
    }
    let mut at = text_sector + position;
    let items = toc.get(at).copied().unwrap_or(0);
    at += 4;
    for _ in 0..items {
        let Some(&kind) = toc.get(at) else { break };
        let text = text_at(&toc, at + 2, charset);
        at += 2 + toc.get(at + 2..).and_then(|rest| rest.iter().position(|&byte| byte == 0)).unwrap_or(0);
        while toc.get(at) == Some(&0) {
            at += 1;
        }
        let key = match kind {
            1 => TagKey::Title,
            2 => TagKey::Artist,
            3 => TagKey::Writer,
            4 => TagKey::Composer,
            5 => TagKey::Arranger,
            6 | 7 => TagKey::Comment,
            8 => TagKey::Copyright,
            _ => continue,
        };
        if let Some(text) = text {
            tags.add(key, text);
        }
    }
    Ok(true)
}
