//! Découpage : unités d'accès d'un tampon, puis segments de sous-flux d'une unité.

use super::truehd_checks as checks;
use super::truehd_decoder::Presentation;
use super::truehd_error::Error;
use super::truehd_major_sync::{self as major_sync, MajorSync};

const HEADER_SIZE: usize = 4;
/// En-tête SMPTE facultatif au début d'un fichier `.mlp`.
const TIMESTAMP_WORD: [u8; 2] = [0x01, 0x10];
const TIMESTAMP_SIZE: usize = 16;

/// Parcourt les unités d'accès, sans les trames AC-3 entrelacées ni le bourrage final.
pub(crate) struct Units<'a> {
    rest: &'a [u8],
}

impl<'a> Units<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let timestamped = data.starts_with(&TIMESTAMP_WORD)
            && data.get(TIMESTAMP_SIZE..).is_some_and(is_major_unit);
        Self {
            rest: if timestamped {
                &data[TIMESTAMP_SIZE..]
            } else {
                data
            },
        }
    }
}

impl<'a> Iterator for Units<'a> {
    type Item = Result<&'a [u8], Error>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(size) = ac3_frame_size(self.rest) {
            self.rest = &self.rest[size..];
        }
        if self.rest.iter().all(|&byte| byte == 0) {
            return None;
        }
        let size = unit_size(self.rest);
        let Some((unit, rest)) = self
            .rest
            .split_at_checked(size)
            .filter(|_| size > HEADER_SIZE)
        else {
            self.rest = &[];
            return Some(Err(Error::Truncated));
        };
        self.rest = rest;
        Some(Ok(unit))
    }
}

fn unit_size(data: &[u8]) -> usize {
    data.first_chunk()
        .map_or(0, |head| usize::from(u16::from_be_bytes(*head) & 0xFFF) * 2)
}

pub(crate) fn is_major_unit(unit: &[u8]) -> bool {
    unit.get(HEADER_SIZE..).is_some_and(major_sync::is_present)
}

/// Taille de la trame AC-3 ou E-AC-3 en tête du tampon, si c'en est une et qu'elle est
/// entière. Son mot de synchronisation est aussi un en-tête possible d'unité TrueHD de
/// 5 870 octets : retenu seulement si elle est majeure ou remplit exactement le tampon.
fn ac3_frame_size(data: &[u8]) -> Option<usize> {
    const KILOBITS: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let head = data.first_chunk::<6>()?;
    if head[..2] != [0x0B, 0x77] || is_major_unit(data) || unit_size(data) == data.len() {
        return None;
    }
    let words = match head[5] >> 3 {
        0..=10 => {
            let code = usize::from(head[4] & 0x3F);
            let rate = KILOBITS.get(code / 2)?;
            match head[4] >> 6 {
                0 => rate * 2,
                1 => rate * 320 / 147 + code % 2,
                2 => rate * 3,
                _ => return None,
            }
        }
        11..=16 => (usize::from(head[2] & 7) << 8 | usize::from(head[3])) + 1,
        _ => return None,
    };
    (words * 2 <= data.len()).then_some(words * 2)
}

/// Données d'un sous-flux dans une unité, contrôlées.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Segment<'a> {
    pub data: &'a [u8],
    /// Le premier bloc porte un en-tête de redémarrage.
    pub restarts: bool,
}

/// Lit la synchronisation majeure de l'unité, si elle en a une.
pub(crate) fn major_sync(
    unit: &[u8],
    wanted: Presentation,
) -> Result<Option<(MajorSync, usize)>, Error> {
    is_major_unit(unit)
        .then(|| MajorSync::parse(&unit[HEADER_SIZE..], wanted))
        .transpose()
}

/// Appelle `visit` pour chaque sous-flux retenu, après contrôle des sommes de l'en-tête et
/// du segment. `major_size` : octets de synchronisation majeure à sauter.
pub(crate) fn for_each_segment<'a>(
    unit: &'a [u8],
    sync: &MajorSync,
    major_size: usize,
    mut visit: impl FnMut(usize, Segment<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
    let directory = unit
        .get(HEADER_SIZE + major_size..)
        .ok_or(Error::Truncated)?;
    // Par sous-flux : drapeaux, fin du segment en mots de 16 bits.
    let mut entries = [(0u8, 0usize); 4];
    let mut size = 0;
    for entry in &mut entries[..sync.substreams] {
        let word = directory.get(size..size + 2).ok_or(Error::Truncated)?;
        *entry = (
            word[0] >> 4,
            (usize::from(word[0] & 0xF) << 8 | usize::from(word[1])) * 2,
        );
        size += if word[0] & 0x80 != 0 { 4 } else { 2 };
    }
    let (directory, data) = directory.split_at_checked(size).ok_or(Error::Truncated)?;
    if checks::nibbles(&unit[..HEADER_SIZE]) ^ checks::nibbles(directory) != 0xF {
        return Err(Error::Checksum("en-tête d'unité"));
    }

    let mut start = 0;
    for (index, &(flags, end)) in entries[..sync.substreams].iter().enumerate() {
        let segment = data
            .get(start..end)
            .ok_or(Error::Invalid("répertoire des sous-flux"))?;
        start = end;
        if sync.selected >> index & 1 == 0 {
            continue;
        }
        let checked = flags & 0b0010 != 0;
        let segment = if checked { verify(segment)? } else { segment };
        visit(
            index,
            Segment {
                data: segment,
                restarts: flags & 0b0100 == 0,
            },
        )?;
    }
    Ok(())
}

/// Contrôle et retire la parité et le CRC qui terminent un segment.
fn verify(segment: &[u8]) -> Result<&[u8], Error> {
    let (data, sums) = segment.split_last_chunk::<2>().ok_or(Error::Truncated)?;
    if checks::substream(data) != (sums[0], sums[1]) {
        return Err(Error::Checksum("sous-flux"));
    }
    Ok(data)
}

#[cfg(test)]
#[path = "truehd_units_tests.rs"]
mod tests;
