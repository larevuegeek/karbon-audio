//! Objets ASF : identifiants (GUID), en-têtes d'objets lus par seek sous budget, et lecture
//! des champs little-endian d'une tranche.

// Sans la feature `wma`, seule la sonde utilise ce module (le lecteur de paquets est retiré).
#![cfg_attr(not(feature = "wma"), allow(dead_code))]

use std::io::{self, Read, Seek, SeekFrom};

pub(crate) type Guid = [u8; 16];

/// GUID dans l'ordre des octets du fichier, depuis sa forme textuelle
/// `aaaaaaaa-bbbb-cccc-dddd-dddddddddddd` (trois premiers champs little-endian).
const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    let a = a.to_le_bytes();
    let b = b.to_le_bytes();
    let c = c.to_le_bytes();
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

pub(crate) const HEADER_OBJECT: Guid =
    guid(0x75B2_2630, 0x668E, 0x11CF, [0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C]);
pub(crate) const FILE_PROPERTIES: Guid =
    guid(0x8CAB_DCA1, 0xA947, 0x11CF, [0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65]);
pub(crate) const STREAM_PROPERTIES: Guid =
    guid(0xB7DC_0791, 0xA9B7, 0x11CF, [0x8E, 0xE6, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65]);
pub(crate) const HEADER_EXTENSION: Guid =
    guid(0x5FBF_03B5, 0xA92E, 0x11CF, [0x8E, 0xE3, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65]);
pub(crate) const EXTENDED_STREAM_PROPERTIES: Guid =
    guid(0x14E6_A5CB, 0xC672, 0x4332, [0x83, 0x99, 0xA9, 0x69, 0x52, 0x06, 0x5B, 0x5A]);
pub(crate) const DATA_OBJECT: Guid =
    guid(0x75B2_2636, 0x668E, 0x11CF, [0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C]);
pub(crate) const AUDIO_MEDIA: Guid =
    guid(0xF869_9E40, 0x5B4D, 0x11CF, [0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C, 0x44, 0x2B]);
pub(crate) const AUDIO_SPREAD: Guid =
    guid(0xBFC3_CD50, 0x618F, 0x11CF, [0x8B, 0xB2, 0x00, 0xAA, 0x00, 0xB4, 0xE2, 0x20]);
pub(crate) const PADDING: Guid =
    guid(0x1806_D474, 0xCADF, 0x4509, [0xA4, 0xBA, 0x9A, 0xAB, 0xCB, 0x96, 0xAA, 0xE8]);
/// Champ réservé de l'objet d'extension d'en-tête.
pub(crate) const HEADER_EXTENSION_RESERVED: Guid =
    guid(0xABD3_D211, 0xA9BA, 0x11CF, [0x8E, 0xE6, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65]);
pub(crate) const CONTENT_DESCRIPTION: Guid =
    guid(0x75B2_2633, 0x668E, 0x11CF, [0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C]);
pub(crate) const EXTENDED_CONTENT_DESCRIPTION: Guid =
    guid(0xD2D0_A440, 0xE307, 0x11D2, [0x97, 0xF0, 0x00, 0xA0, 0xC9, 0x5E, 0xA8, 0x50]);
pub(crate) const METADATA: Guid =
    guid(0xC5F8_CBEA, 0x5BAF, 0x4877, [0x84, 0x67, 0xAA, 0x8C, 0x44, 0xFA, 0x4C, 0xCA]);
pub(crate) const METADATA_LIBRARY: Guid =
    guid(0x4423_1C94, 0x9498, 0x49D1, [0xA1, 0x41, 0x1D, 0x13, 0x4E, 0x45, 0x70, 0x54]);
#[cfg(test)]
pub(crate) const NO_ERROR_CORRECTION: Guid =
    guid(0x20FB_5700, 0x5B55, 0x11CF, [0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C, 0x44, 0x2B]);

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Objet ASF : GUID, début du contenu (après les 24 octets d'en-tête) et fin.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ObjectHeader {
    pub guid: Guid,
    pub content: u64,
    pub end: u64,
}

/// Lecture d'objets par seek ; `remaining` borne les octets lus (le saut d'un objet est gratuit).
pub(crate) struct ObjectReader<'a, S> {
    pub source: &'a mut S,
    pub remaining: usize,
}

impl<S: Read + Seek> ObjectReader<'_, S> {
    /// Lit `bytes` à `position` ; `false` si le budget est épuisé.
    pub(crate) fn read_at(&mut self, position: u64, bytes: &mut [u8]) -> io::Result<bool> {
        if bytes.len() > self.remaining {
            return Ok(false);
        }
        self.remaining -= bytes.len();
        self.source.seek(SeekFrom::Start(position))?;
        self.source.read_exact(bytes)?;
        Ok(true)
    }

    /// Objet commençant à `start`, contenu dans [.., `parent_end`) ; `None` en fin de parent
    /// ou budget épuisé.
    pub(crate) fn object_at(
        &mut self,
        start: u64,
        parent_end: u64,
    ) -> io::Result<Option<ObjectHeader>> {
        if parent_end.saturating_sub(start) < 24 {
            return Ok(None);
        }
        let mut header = [0; 24];
        if !self.read_at(start, &mut header)? {
            return Ok(None);
        }
        let size = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let end = start.checked_add(size).ok_or_else(|| invalid("Taille d'objet ASF trop grande"))?;
        if size < 24 || end > parent_end {
            return Err(invalid("Objet ASF hors des limites de son parent"));
        }
        Ok(Some(ObjectHeader {
            guid: header[..16].try_into().unwrap(),
            content: start + 24,
            end,
        }))
    }

    /// Contenu complet d'un objet, borné à `limit` octets ; `None` si trop grand ou hors budget.
    pub(crate) fn content(
        &mut self,
        object: &ObjectHeader,
        limit: usize,
    ) -> io::Result<Option<Vec<u8>>> {
        let length = object.end - object.content;
        if length > limit as u64 || length as usize > self.remaining {
            return Ok(None);
        }
        let mut bytes = vec![0; length as usize];
        Ok(self.read_at(object.content, &mut bytes)?.then_some(bytes))
    }
}

/// Lecture séquentielle little-endian d'une tranche ; `None` en fin de tranche.
pub(crate) struct LeCursor<'a> {
    data: &'a [u8],
    pub position: usize,
}

impl<'a> LeCursor<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(crate) fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.position.checked_add(count)?;
        let bytes = self.data.get(self.position..end)?;
        self.position = end;
        Some(bytes)
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.bytes(2)?.try_into().ok()?))
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }

    pub(crate) fn guid(&mut self) -> Option<Guid> {
        self.bytes(16)?.try_into().ok()
    }

    /// Champ de longueur variable ASF : type 0 (absent, `default`), 1 (octet), 2 (mot), 3 (double mot).
    pub(crate) fn sized(&mut self, kind: u8, default: u32) -> Option<u32> {
        match kind & 3 {
            0 => Some(default),
            1 => self.u8().map(u32::from),
            2 => self.u16().map(u32::from),
            _ => self.u32(),
        }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }
}
