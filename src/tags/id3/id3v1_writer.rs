//! Écriture d'un tag ID3v1.1 (128 octets) : champs tronqués en ISO-8859-1, numéro de piste
//! dans le commentaire, genre retrouvé dans la liste ID3v1 (255 sinon).

use super::id3v1_reader::ID3V1_LEN;
use crate::tags::tag_keys::ID3V1_GENRES;
use crate::tags::tag_model::{TagKey, Tags};

fn field(text: Option<&str>, len: usize) -> Vec<u8> {
    let mut bytes: Vec<u8> = text.unwrap_or("").chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).take(len).collect();
    bytes.resize(len, 0);
    bytes
}

pub(crate) fn id3v1_tag(tags: &Tags) -> [u8; ID3V1_LEN] {
    let mut tag = Vec::with_capacity(ID3V1_LEN);
    tag.extend_from_slice(b"TAG");
    tag.extend(field(tags.title(), 30));
    tag.extend(field(tags.artist(), 30));
    tag.extend(field(tags.album(), 30));
    tag.extend(field(tags.year().map(|year| year.to_string()).as_deref(), 4));
    let track = tags.track_number().filter(|&track| track <= 255);
    match track {
        Some(track) => {
            tag.extend(field(tags.get(&TagKey::Comment), 28));
            tag.extend_from_slice(&[0, track as u8]);
        }
        None => tag.extend(field(tags.get(&TagKey::Comment), 30)),
    }
    let genre = tags.get(&TagKey::Genre).and_then(|genre| ID3V1_GENRES.iter().position(|known| known.eq_ignore_ascii_case(genre.trim())));
    tag.push(genre.map_or(255, |index| index as u8));
    tag.try_into().unwrap()
}
