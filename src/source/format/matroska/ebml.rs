//! EBML, la syntaxe binaire de Matroska : chaque élément est un identifiant, une taille et
//! un contenu. Identifiant et taille sont des entiers à longueur variable (« vint ») : le
//! nombre de zéros en tête du premier octet donne la longueur (1 à 8 octets). L'identifiant
//! garde ce marqueur, la taille le retire ; une taille entièrement à 1 signifie « inconnue »
//! (flux en direct : l'élément court jusqu'au prochain élément de même niveau).

use std::io::{self, Read};

/// Taille inconnue d'un élément.
pub(crate) const UNKNOWN_SIZE: u64 = u64::MAX;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Longueur d'un vint d'après son premier octet (`None` pour 0, invalide).
fn vint_len(first: u8) -> Option<usize> {
    (first != 0).then(|| first.leading_zeros() as usize + 1)
}

/// Identifiant d'élément (marqueur conservé, 4 octets au plus) et sa longueur.
pub(crate) fn read_id(bytes: &[u8]) -> Option<(u32, usize)> {
    let len = vint_len(*bytes.first()?)?;
    if len > 4 || bytes.len() < len {
        return None;
    }
    Some((bytes[..len].iter().fold(0, |id, &byte| (id << 8) | u32::from(byte)), len))
}

/// Vint non signé sans marqueur et sa longueur ; `UNKNOWN_SIZE` si tous ses bits valent 1.
pub(crate) fn read_vint(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = vint_len(first)?;
    if bytes.len() < len {
        return None;
    }
    let marker = 0x80u8 >> (len - 1);
    let mut value = u64::from(first & (marker.wrapping_sub(1)));
    for &byte in &bytes[1..len] {
        value = (value << 8) | u64::from(byte);
    }
    let all_ones = (1u64 << (7 * len)) - 1;
    Some((if value == all_ones { UNKNOWN_SIZE } else { value }, len))
}

/// Vint signé du laçage EBML : valeur décalée de 2^(7n−1) − 1.
pub(crate) fn read_signed_vint(bytes: &[u8]) -> Option<(i64, usize)> {
    let (value, len) = read_vint(bytes)?;
    let raw = if value == UNKNOWN_SIZE { (1u64 << (7 * len)) - 1 } else { value };
    Some((raw as i64 - ((1i64 << (7 * len - 1)) - 1), len))
}

/// En-tête d'élément lu dans un flux : (identifiant, taille, longueur de l'en-tête).
/// `None` à la fin propre du flux.
pub(crate) fn read_header(source: &mut impl Read) -> io::Result<Option<(u32, u64, u64)>> {
    let mut bytes = [0u8; 12];
    match source.read(&mut bytes[..1])? {
        0 => return Ok(None),
        _ => {}
    }
    let id_len = vint_len(bytes[0]).filter(|&len| len <= 4).ok_or_else(|| invalid("Identifiant EBML invalide"))?;
    source.read_exact(&mut bytes[1..id_len + 1])?;
    let size_len = vint_len(bytes[id_len]).ok_or_else(|| invalid("Taille EBML invalide"))?;
    source.read_exact(&mut bytes[id_len + 1..id_len + size_len])?;
    let (id, _) = read_id(&bytes[..id_len]).ok_or_else(|| invalid("Identifiant EBML invalide"))?;
    let (size, _) = read_vint(&bytes[id_len..id_len + size_len]).ok_or_else(|| invalid("Taille EBML invalide"))?;
    Ok(Some((id, size, (id_len + size_len) as u64)))
}

/// Enfants d'un élément maître chargé en mémoire : (identifiant, contenu). Un enfant
/// tronqué ou de taille inconnue termine le parcours.
pub(crate) struct Children<'a> {
    bytes: &'a [u8],
}

pub(crate) fn children(bytes: &[u8]) -> Children<'_> {
    Children { bytes }
}

impl<'a> Iterator for Children<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (id, id_len) = read_id(self.bytes)?;
        let (size, size_len) = read_vint(&self.bytes[id_len..])?;
        let start = id_len + size_len;
        let available = self.bytes.len() - start;
        let len = if size == UNKNOWN_SIZE { available } else { usize::try_from(size).ok()?.min(available) };
        let content = &self.bytes[start..start + len];
        self.bytes = if size == UNKNOWN_SIZE { &[] } else { &self.bytes[start + len..] };
        Some((id, content))
    }
}

/// Entier non signé big-endian (0 à 8 octets).
pub(crate) fn uint(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).fold(0, |value, &byte| (value << 8) | u64::from(byte))
}

/// Entier signé big-endian (0 à 8 octets).
pub(crate) fn int(bytes: &[u8]) -> i64 {
    match bytes.len() {
        0 => 0,
        len @ 1..=8 => ((uint(bytes) << (64 - 8 * len)) as i64) >> (64 - 8 * len),
        _ => uint(&bytes[..8]) as i64,
    }
}

/// Flottant sur 4 ou 8 octets (0 pour une autre taille).
pub(crate) fn float(bytes: &[u8]) -> f64 {
    match bytes.len() {
        4 => f64::from(f32::from_be_bytes(bytes.try_into().unwrap())),
        8 => f64::from_be_bytes(bytes.try_into().unwrap()),
        _ => 0.0,
    }
}

/// Chaîne ASCII ou UTF-8, sans les zéros de fin.
pub(crate) fn string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
#[path = "ebml_tests.rs"]
mod tests;
