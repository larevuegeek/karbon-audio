//! Tag ID3v1 (128 derniers octets du fichier) : titre, artiste, album (30 caractères),
//! année, commentaire (28 caractères et numéro de piste en v1.1), genre numéroté.

use super::super::tag_keys::ID3V1_GENRES;
use super::super::tag_model::{TagKey, Tags};

pub(crate) const ID3V1_LEN: usize = 128;

/// Octets de tête qui suffisent à reconnaître un tag.
pub(crate) const ID3V1_HEAD: usize = 9;

/// Signature `TAG`, sauf au milieu d'un en-tête `APETAGEX` (bloc APE de 131 octets).
pub(crate) fn is_id3v1(head: &[u8]) -> bool {
    head.starts_with(b"TAG") && !head.starts_with(b"TAGEX\xD0\x07\0\0") && !head.starts_with(b"TAGEX\xE8\x03\0\0")
}

/// Champ texte : ISO-8859-1, complété par des octets nuls ou des espaces.
fn field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    let text: String = bytes[..end].iter().map(|&byte| char::from(byte)).collect();
    text.trim_end().to_string()
}

/// Lit les 128 octets d'un tag `TAG` ; `None` sans signature.
pub fn parse_id3v1(bytes: &[u8]) -> Option<Tags> {
    if bytes.len() < ID3V1_LEN || !is_id3v1(bytes) {
        return None;
    }
    let mut tags = Tags::default();
    let mut add = |key: TagKey, value: String| {
        if !value.is_empty() {
            tags.add(key, value);
        }
    };
    add(TagKey::Title, field(&bytes[3..33]));
    add(TagKey::Artist, field(&bytes[33..63]));
    add(TagKey::Album, field(&bytes[63..93]));
    add(TagKey::Date, field(&bytes[93..97]));
    // v1.1 : octet 28 du commentaire nul, numéro de piste dans l'octet 29.
    if bytes[125] == 0 && bytes[126] != 0 {
        add(TagKey::Comment, field(&bytes[97..125]));
        add(TagKey::TrackNumber, bytes[126].to_string());
    } else {
        add(TagKey::Comment, field(&bytes[97..127]));
    }
    // Bloc entièrement nul : le genre 0 (« Blues ») n'a pas été choisi.
    let chosen = bytes[127] != 0 || !tags.is_empty();
    if let Some(genre) = ID3V1_GENRES.get(usize::from(bytes[127])).filter(|_| chosen) {
        tags.add(TagKey::Genre, (*genre).to_string());
    }
    Some(tags)
}
