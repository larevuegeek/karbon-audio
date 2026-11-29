//! Page Ogg (RFC 3533) : en-tête de 27 octets, table de segments, contenu et CRC-32.

use super::ogg_crc::{ogg_crc32, ogg_crc32_update};

pub(crate) const OGG_HEADER_LEN: usize = 27;
/// En-tête, table de 255 segments et 255 segments pleins.
pub(crate) const OGG_PAGE_MAX_LEN: usize = OGG_HEADER_LEN + 255 + 255 * 255;
/// Position granulaire « aucun paquet ne se termine dans cette page ».
pub(crate) const OGG_NO_GRANULE: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OggPageHeader {
    /// Le premier paquet continue celui de la page précédente.
    pub continued: bool,
    /// Première page du flux logique (BOS).
    pub first: bool,
    /// Dernière page du flux logique (EOS).
    pub last: bool,
    pub granule: u64,
    pub serial: u32,
    pub sequence: u32,
    pub segments: usize,
    /// Longueur totale de la page, en-tête compris.
    pub length: usize,
}

impl OggPageHeader {
    pub(crate) fn lacing<'a>(&self, page: &'a [u8]) -> &'a [u8] {
        &page[OGG_HEADER_LEN..OGG_HEADER_LEN + self.segments]
    }

    pub(crate) fn body<'a>(&self, page: &'a [u8]) -> &'a [u8] {
        &page[OGG_HEADER_LEN + self.segments..self.length]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OggPageCheck {
    Valid(OggPageHeader),
    /// Il faut au moins ce nombre d'octets pour juger la page.
    Incomplete(usize),
    Invalid,
}

/// Vérifie la page placée au début de `bytes` : signature, version, drapeaux et CRC.
pub(crate) fn check_ogg_page(bytes: &[u8]) -> OggPageCheck {
    if bytes.len() < OGG_HEADER_LEN {
        return OggPageCheck::Incomplete(OGG_HEADER_LEN);
    }
    if &bytes[..4] != b"OggS" || bytes[4] != 0 || bytes[5] & 0xF8 != 0 {
        return OggPageCheck::Invalid;
    }
    let segments = usize::from(bytes[26]);
    if bytes.len() < OGG_HEADER_LEN + segments {
        return OggPageCheck::Incomplete(OGG_HEADER_LEN + segments);
    }
    let body: usize = bytes[OGG_HEADER_LEN..OGG_HEADER_LEN + segments]
        .iter()
        .map(|&size| usize::from(size))
        .sum();
    let length = OGG_HEADER_LEN + segments + body;
    if bytes.len() < length {
        return OggPageCheck::Incomplete(length);
    }
    let expected = u32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
    // Le CRC se calcule avec son propre champ à zéro.
    let mut crc = ogg_crc32(&bytes[..22]);
    crc = ogg_crc32_update(crc, &[0; 4]);
    crc = ogg_crc32_update(crc, &bytes[26..length]);
    if crc != expected {
        return OggPageCheck::Invalid;
    }
    let flags = bytes[5];
    OggPageCheck::Valid(OggPageHeader {
        continued: flags & 1 != 0,
        first: flags & 2 != 0,
        last: flags & 4 != 0,
        granule: u64::from_le_bytes(bytes[6..14].try_into().unwrap()),
        serial: u32::from_le_bytes(bytes[14..18].try_into().unwrap()),
        sequence: u32::from_le_bytes(bytes[18..22].try_into().unwrap()),
        segments,
        length,
    })
}

/// Nombre de paquets qui se terminent dans la page (valeur de laçage inférieure à 255).
pub(crate) fn completed_packets(lacing: &[u8]) -> usize {
    lacing.iter().filter(|&&size| size < 255).count()
}

/// Longueur du premier paquet de la page s'il s'y termine.
pub(crate) fn first_packet_len(lacing: &[u8]) -> Option<usize> {
    let last = lacing.iter().position(|&size| size < 255)?;
    Some(lacing[..=last].iter().map(|&size| usize::from(size)).sum())
}
