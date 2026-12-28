//! Repérage des flux logiques d'un fichier Ogg : pages BOS initiales et dernière position
//! granulaire d'un flux (durée totale), lue depuis la fin du fichier.

use super::ogg_page::{OGG_NO_GRANULE, OGG_PAGE_MAX_LEN, first_packet_len};
use super::ogg_reader::OggReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

/// Au-delà, les pages BOS supplémentaires sont ignorées.
const MAX_STREAMS: usize = 256;
/// Au-delà, les maillons suivants sont ignorés.
const MAX_LINKS: usize = 4096;
/// Fenêtre de la recherche arrière : contient toujours au moins une page entière.
const END_WINDOW: u64 = 2 * OGG_PAGE_MAX_LEN as u64;
/// Recherche arrière bornée : au-delà (long maillon chaîné d'un autre flux), durée inconnue.
const END_SCAN_LIMIT: u64 = 16 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OggBosPage {
    pub serial: u32,
    pub sequence: u32,
    /// Premier paquet, s'il se termine dans la page.
    pub packet: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OggStreamStart {
    pub streams: Vec<OggBosPage>,
    /// Première page qui n'est pas une page BOS.
    pub data_offset: u64,
}

/// Lit les pages BOS qui commencent à `from` : début du fichier, ou d'un maillon chaîné.
pub(crate) fn read_ogg_stream_start(reader: &mut OggReader, from: u64) -> io::Result<OggStreamStart> {
    reader.reposition(from)?;
    let mut streams = Vec::new();
    loop {
        let Some(page) = reader.next_page()? else {
            if streams.is_empty() {
                return Err(invalid_data("Aucune page Ogg valide"));
            }
            return Ok(OggStreamStart {
                streams,
                data_offset: reader.file_len(),
            });
        };
        let header = page.header;
        if !header.first {
            if streams.is_empty() {
                return Err(unsupported("Première page Ogg sans début de flux"));
            }
            return Ok(OggStreamStart {
                streams,
                data_offset: page.offset,
            });
        }
        if streams.len() >= MAX_STREAMS
            || streams
                .iter()
                .any(|stream: &OggBosPage| stream.serial == header.serial)
        {
            continue;
        }
        let bytes = reader.page_bytes();
        let packet = first_packet_len(header.lacing(bytes)).map(|len| header.body(bytes)[..len].to_vec());
        streams.push(OggBosPage {
            serial: header.serial,
            sequence: header.sequence,
            packet,
        });
    }
}

/// Dernière position granulaire valide du flux `serial`, cherchée depuis la fin sans
/// descendre sous `floor`.
pub(crate) fn read_ogg_last_granule(
    reader: &mut OggReader,
    serial: u32,
    floor: u64,
) -> io::Result<Option<u64>> {
    let mut end = reader.file_len();
    let limit = end.saturating_sub(END_SCAN_LIMIT).max(floor);
    while end > limit {
        let start = end.saturating_sub(END_WINDOW).max(limit);
        reader.reposition(start)?;
        let mut found = None;
        while let Some(page) = reader.next_page()? {
            if page.offset >= end {
                break;
            }
            if page.header.serial == serial && page.header.granule != OGG_NO_GRANULE {
                found = Some(page.header.granule);
            }
        }
        if found.is_some() {
            return Ok(found);
        }
        end = start;
    }
    Ok(None)
}

/// Débuts des maillons d'un fichier chaîné (enregistrement d'une radio, fichiers mis bout à bout) :
/// un seul, 0, pour un fichier ordinaire. Quelques lectures par maillon, jamais tout le fichier.
pub(crate) fn read_ogg_links(reader: &mut OggReader) -> io::Result<Vec<u64>> {
    let mut links = vec![0];
    let last = last_serial(reader)?;
    while links.len() < MAX_LINKS {
        let start = read_ogg_stream_start(reader, links[links.len() - 1])?;
        let serials: Vec<u32> = start.streams.iter().map(|stream| stream.serial).collect();
        if last.is_none_or(|last| serials.contains(&last)) {
            break;
        }
        let Some(next) = next_link(reader, &serials, start.data_offset)? else {
            break;
        };
        links.push(next);
    }
    Ok(links)
}

/// Numéro de série de la dernière page.
fn last_serial(reader: &mut OggReader) -> io::Result<Option<u32>> {
    reader.reposition(reader.file_len().saturating_sub(END_WINDOW))?;
    let mut last = None;
    while let Some(page) = reader.next_page()? {
        last = Some(page.header.serial);
    }
    Ok(last)
}

/// Première page BOS d'un autre maillon après `low`, page du maillon `serials`.
fn next_link(reader: &mut OggReader, serials: &[u32], mut low: u64) -> io::Result<Option<u64>> {
    let mut high = reader.file_len();
    while high - low > END_WINDOW {
        let middle = low + (high - low) / 2;
        reader.reposition(middle)?;
        match reader.next_page()? {
            Some(page) if page.offset < high && serials.contains(&page.header.serial) => low = page.offset,
            _ => high = middle,
        }
    }
    reader.reposition(low)?;
    while let Some(page) = reader.next_page()? {
        if page.header.first && !serials.contains(&page.header.serial) {
            return Ok(Some(page.offset));
        }
    }
    Ok(None)
}
