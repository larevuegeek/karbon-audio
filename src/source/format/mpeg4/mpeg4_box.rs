//! Boxes ISO BMFF déjà chargées en mémoire : parcours des enfants et lecture des champs.
//! Toute lecture est bornée par la box : une taille incohérente arrête le parcours.

use crate::decoder::invalid_data;
use std::io;

#[derive(Debug, Clone, Copy)]
pub(super) struct Mpeg4Box<'a> {
    pub kind: [u8; 4],
    pub payload: &'a [u8],
}

/// Enfants successifs d'une box ; s'arrête à la première taille invalide.
pub(super) struct BoxIter<'a> {
    data: &'a [u8],
}

pub(super) fn boxes(data: &[u8]) -> BoxIter<'_> {
    BoxIter { data }
}

impl<'a> Iterator for BoxIter<'a> {
    type Item = Mpeg4Box<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let header = self.data.get(..8)?;
        let kind: [u8; 4] = header[4..8].try_into().unwrap();
        let (size, header_len) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => (self.data.len() as u64, 8),
            1 => {
                let extended = self.data.get(8..16)?;
                (u64::from_be_bytes(extended.try_into().unwrap()), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header_len || size > self.data.len() as u64 {
            self.data = &[];
            return None;
        }
        let (current, rest) = self.data.split_at(size as usize);
        self.data = rest;
        Some(Mpeg4Box {
            kind,
            payload: &current[header_len as usize..],
        })
    }
}

/// Premier enfant du type demandé.
pub(super) fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data)
        .find(|item| &item.kind == kind)
        .map(|item| item.payload)
}

/// Descendant atteint par une suite de types.
pub(super) fn descendant<'a>(mut data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    for kind in path {
        data = child(data, kind)?;
    }
    Some(data)
}

/// Lecteur big-endian borné d'un contenu de box.
pub(super) struct FieldReader<'a> {
    data: &'a [u8],
    position: usize,
}

fn truncated() -> io::Error {
    invalid_data("Box MPEG-4 tronquée")
}

impl<'a> FieldReader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(super) fn bytes(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let end = self.position.checked_add(count).ok_or_else(truncated)?;
        let bytes = self.data.get(self.position..end).ok_or_else(truncated)?;
        self.position = end;
        Ok(bytes)
    }

    pub(super) fn skip(&mut self, count: usize) -> io::Result<()> {
        self.bytes(count).map(|_| ())
    }

    pub(super) fn u8(&mut self) -> io::Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub(super) fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes(self.bytes(2)?.try_into().unwrap()))
    }

    pub(super) fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    pub(super) fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.bytes(8)?.try_into().unwrap()))
    }

    /// Version et drapeaux d'une FullBox.
    pub(super) fn full_box(&mut self) -> io::Result<(u8, u32)> {
        let word = self.u32()?;
        Ok(((word >> 24) as u8, word & 0x00FF_FFFF))
    }

    pub(super) fn remaining(&self) -> usize {
        self.data.len() - self.position
    }

    pub(super) fn rest(&self) -> &'a [u8] {
        &self.data[self.position..]
    }
}
