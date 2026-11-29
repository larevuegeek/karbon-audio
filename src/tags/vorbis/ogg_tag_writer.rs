//! Écriture des commentaires d'un fichier Ogg (premier flux audio : Vorbis, Opus, Speex,
//! FLAC). Les paquets d'en-tête du flux sont reconstruits et repaginés ; le paquet
//! d'identification garde sa page (pour FLAC, son nombre de paquets d'en-tête est mis à jour).
//!
//! - Vorbis : `\x03vorbis`, commentaires, bit de trame ; le paquet de configuration suit.
//! - Opus : `OpusTags`, commentaires, puis remplissage nul, ou les données binaires
//!   d'origine qui suivaient les commentaires (premier octet impair, RFC 7845).
//! - Speex : commentaires seuls ; les en-têtes supplémentaires suivent.
//! - FLAC : un bloc par paquet (blocs conservés, VORBIS_COMMENT, PICTURE, PADDING).
//!
//! Les images sont écrites en `METADATA_BLOCK_PICTURE` (en blocs PICTURE pour FLAC).
//!
//! Sur place quand les nouvelles pages d'en-tête ont exactement le nombre et la taille des
//! anciennes, en ajustant le remplissage (Opus, FLAC). Sinon réécriture : pages d'en-tête
//! neuves, puis pages suivantes du flux renumérotées (CRC recalculé) ; les autres flux sont
//! recopiés tels quels. Seul le premier maillon d'un fichier chaîné est modifié.

use super::vorbis_comment::{build_flac_picture, build_vorbis_comment, vorbis_vendor};
use crate::source::format::ogg::ogg_crc32;
use crate::tags::tag_model::Tags;
use crate::tags::write::file_rewrite::{patch_in_place, read_range, rewrite_atomically};
use crate::tags::write::{WriteOptions, WriteOutcome};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Pages parcourues au plus pour trouver les en-têtes.
const MAX_HEADER_PAGES: usize = 4096;
/// Paquet d'en-tête le plus grand accepté.
const MAX_PACKET: usize = 64 << 20;
const NO_GRANULE: u64 = u64::MAX;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Vorbis,
    Opus,
    Speex,
    Flac,
}

/// Page lue : position, numéro de flux, séquence, drapeaux, position de granule, octets.
struct Page {
    offset: u64,
    len: u64,
    serial: u32,
    sequence: u32,
    flags: u8,
    granule: u64,
    raw: Vec<u8>,
}

impl Page {
    fn lacing(&self) -> &[u8] {
        &self.raw[27..27 + usize::from(self.raw[26])]
    }

    fn body(&self) -> &[u8] {
        &self.raw[27 + usize::from(self.raw[26])..]
    }
}

fn read_page(source: &mut (impl Read + Seek), offset: u64) -> io::Result<Option<Page>> {
    source.seek(SeekFrom::Start(offset))?;
    let mut header = [0u8; 27];
    match source.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    if &header[..4] != b"OggS" {
        return Ok(None);
    }
    let mut lacing = vec![0u8; usize::from(header[26])];
    source.read_exact(&mut lacing)?;
    let body_len: usize = lacing.iter().map(|&size| usize::from(size)).sum();
    let mut raw = header.to_vec();
    raw.extend_from_slice(&lacing);
    raw.resize(27 + lacing.len() + body_len, 0);
    source.read_exact(&mut raw[27 + lacing.len()..])?;
    Ok(Some(Page {
        offset,
        len: raw.len() as u64,
        serial: u32::from_le_bytes(header[14..18].try_into().unwrap()),
        sequence: u32::from_le_bytes(header[18..22].try_into().unwrap()),
        flags: header[5],
        granule: u64::from_le_bytes(header[6..14].try_into().unwrap()),
        raw,
    }))
}

/// Page encodée (CRC calculé).
fn encode_page(serial: u32, sequence: u32, flags: u8, granule: u64, lacing: &[u8], body: &[u8]) -> Vec<u8> {
    let mut page = b"OggS\0".to_vec();
    page.push(flags);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&[0; 4]);
    page.push(lacing.len() as u8);
    page.extend_from_slice(lacing);
    page.extend_from_slice(body);
    let crc = ogg_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

/// Pagination de paquets d'en-tête à partir de la séquence `sequence` : segments de 255
/// octets au plus (un segment plus court, éventuellement vide, termine un paquet), 255
/// segments par page. Position de granule 0 sur une page où un paquet se termine, -1 sinon.
fn paginate(packets: &[Vec<u8>], serial: u32, sequence: u32) -> Vec<Vec<u8>> {
    // (début dans le paquet, taille, fin de paquet, indice du paquet)
    let mut segments: Vec<(usize, usize, bool, usize)> = Vec::new();
    for (index, packet) in packets.iter().enumerate() {
        let mut start = 0;
        loop {
            let size = (packet.len() - start).min(255);
            segments.push((start, size, size < 255, index));
            start += size;
            if size < 255 {
                break;
            }
        }
    }
    let mut pages = Vec::new();
    let mut continued = false;
    for (page_index, chunk) in segments.chunks(255).enumerate() {
        let lacing: Vec<u8> = chunk.iter().map(|&(_, size, ..)| size as u8).collect();
        let body: Vec<u8> = chunk.iter().flat_map(|&(start, size, _, index)| packets[index][start..start + size].iter().copied()).collect();
        let ends = chunk.iter().any(|&(_, _, end, _)| end);
        let flags = u8::from(continued);
        pages.push(encode_page(serial, sequence + page_index as u32, flags, if ends { 0 } else { NO_GRANULE }, &lacing, &body));
        continued = !chunk.last().unwrap().2;
    }
    pages
}

/// En-têtes du premier flux audio : genre, numéro de flux, paquets, pages qui les portent.
struct Headers {
    kind: Kind,
    serial: u32,
    packets: Vec<Vec<u8>>,
    pages: Vec<Page>,
}

fn kind_of(packet: &[u8]) -> Option<Kind> {
    if packet.starts_with(b"\x01vorbis") {
        Some(Kind::Vorbis)
    } else if packet.starts_with(b"OpusHead") {
        Some(Kind::Opus)
    } else if packet.starts_with(b"Speex   ") {
        Some(Kind::Speex)
    } else if packet.starts_with(b"\x7FFLAC") {
        Some(Kind::Flac)
    } else {
        None
    }
}

/// Nombre de paquets d'en-tête, d'après le premier (`None` : jusqu'au dernier bloc FLAC).
fn header_count(kind: Kind, first: &[u8]) -> Option<usize> {
    match kind {
        Kind::Vorbis => Some(3),
        Kind::Opus => Some(2),
        Kind::Speex => Some(2 + first.get(68..72).map_or(0, |bytes| u32::from_le_bytes(bytes.try_into().unwrap()) as usize).min(16)),
        Kind::Flac => match first.get(7..9).map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]])) {
            Some(0) | None => None,
            Some(count) => Some(1 + usize::from(count)),
        },
    }
}

fn read_headers(source: &mut (impl Read + Seek)) -> io::Result<Headers> {
    let mut offset = 0u64;
    let mut target: Option<(Kind, u32)> = None;
    let (mut packets, mut pages): (Vec<Vec<u8>>, Vec<Page>) = (Vec::new(), Vec::new());
    let mut partial = Vec::new();
    for _ in 0..MAX_HEADER_PAGES {
        let Some(page) = read_page(source, offset)? else { break };
        offset += page.len;
        if target.is_none() {
            if page.flags & 0x02 == 0 {
                break;
            }
            match kind_of(page.body()) {
                Some(kind) => target = Some((kind, page.serial)),
                None => continue,
            }
        }
        let (kind, serial) = target.unwrap();
        if page.serial != serial {
            continue;
        }
        let mut start = 0;
        let mut done = false;
        let (lacing, body) = (page.lacing().to_vec(), page.body().to_vec());
        for (index, &size) in lacing.iter().enumerate() {
            if done {
                return Err(unsupported("Ogg : données audio sur la dernière page d'en-tête"));
            }
            partial.extend_from_slice(&body[start..start + usize::from(size)]);
            start += usize::from(size);
            if partial.len() > MAX_PACKET {
                return Err(invalid("Paquet d'en-tête Ogg trop grand"));
            }
            if size < 255 {
                let packet = std::mem::take(&mut partial);
                let finished = match header_count(kind, packets.first().unwrap_or(&packet)) {
                    Some(count) => packets.len() + 1 >= count,
                    // FLAC sans nombre annoncé : jusqu'au bloc marqué « dernier ».
                    None => !packets.is_empty() && packet.first().is_some_and(|&head| head & 0x80 != 0),
                };
                packets.push(packet);
                if finished {
                    done = true;
                    // La page doit finir avec le dernier paquet d'en-tête.
                    if index + 1 != lacing.len() {
                        return Err(unsupported("Ogg : données audio sur la dernière page d'en-tête"));
                    }
                }
            }
        }
        pages.push(page);
        if done {
            return Ok(Headers { kind, serial, packets, pages });
        }
    }
    Err(invalid("En-têtes Ogg incomplets"))
}

/// Paquets d'en-tête secondaires (après l'identification) pour un remplissage donné, et
/// le paquet d'identification s'il change (FLAC).
fn build_packets(headers: &Headers, tags: &Tags, padding: usize) -> (Option<Vec<u8>>, Vec<Vec<u8>>) {
    let old = &headers.packets;
    let vendor_of = |comment: &[u8]| vorbis_vendor(comment).unwrap_or_else(|| concat!("karbon-audio ", env!("CARGO_PKG_VERSION")).to_string());
    match headers.kind {
        Kind::Vorbis => {
            let body = old[1].strip_prefix(b"\x03vorbis").unwrap_or(&[]);
            let mut comment = b"\x03vorbis".to_vec();
            comment.extend(build_vorbis_comment(tags, &vendor_of(body), true));
            comment.push(1);
            comment.resize(comment.len() + padding, 0);
            let mut packets = vec![comment];
            packets.extend(old[2..].iter().cloned());
            (None, packets)
        }
        Kind::Opus => {
            let body = old[1].strip_prefix(b"OpusTags").unwrap_or(&[]);
            let mut comment = b"OpusTags".to_vec();
            comment.extend(build_vorbis_comment(tags, &vendor_of(body), true));
            // Données binaires d'origine après les commentaires (premier octet impair).
            let trailing = comment_end(body).and_then(|end| body.get(end..)).filter(|rest| rest.first().is_some_and(|byte| byte & 1 == 1));
            match trailing {
                Some(binary) => comment.extend_from_slice(binary),
                None => comment.resize(comment.len() + padding, 0),
            }
            (None, vec![comment])
        }
        Kind::Speex => {
            let mut comment = build_vorbis_comment(tags, &vendor_of(&old[1]), true);
            comment.resize(comment.len() + padding, 0);
            let mut packets = vec![comment];
            packets.extend(old[2..].iter().cloned());
            (None, packets)
        }
        Kind::Flac => {
            let vendor = old[1..].iter().find(|packet| packet.first().is_some_and(|&head| head & 0x7F == 4)).map(|packet| vendor_of(&packet[4..]));
            let vendor = vendor.unwrap_or_else(|| vendor_of(&[]));
            let mut blocks: Vec<(u8, Vec<u8>)> = old[1..]
                .iter()
                .filter(|packet| packet.len() >= 4 && !matches!(packet[0] & 0x7F, 1 | 4 | 6))
                .map(|packet| (packet[0] & 0x7F, packet[4..].to_vec()))
                .collect();
            blocks.push((4, build_vorbis_comment(tags, &vendor, false)));
            for picture in &tags.pictures {
                blocks.push((6, build_flac_picture(picture)));
            }
            blocks.push((1, vec![0; padding]));
            let count = blocks.len();
            let packets: Vec<Vec<u8>> = blocks
                .into_iter()
                .enumerate()
                .map(|(index, (kind, content))| {
                    let mut packet = vec![kind | if index + 1 == count { 0x80 } else { 0 }];
                    packet.extend_from_slice(&(content.len().min((1 << 24) - 1) as u32).to_be_bytes()[1..]);
                    packet.extend(content);
                    packet
                })
                .collect();
            let mut first = old[0].clone();
            if first.len() >= 9 {
                first[7..9].copy_from_slice(&(count as u16).to_be_bytes());
            }
            (Some(first), packets)
        }
    }
}

/// Fin de la liste de commentaires (après le dernier champ).
fn comment_end(body: &[u8]) -> Option<usize> {
    let u32_at = |at: usize| body.get(at..at + 4).map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()) as usize);
    let mut position = 4 + u32_at(0)?;
    let count = u32_at(position)?;
    position += 4;
    for _ in 0..count {
        position += 4 + u32_at(position)?;
    }
    (position <= body.len()).then_some(position)
}

/// Pages d'en-tête neuves : la première (identification) puis les secondaires.
fn header_pages(headers: &Headers, first: &Option<Vec<u8>>, secondary: &[Vec<u8>]) -> (Option<Vec<u8>>, Vec<Vec<u8>>) {
    let first_page = &headers.pages[0];
    let new_first = first.as_ref().map(|packet| encode_page(headers.serial, first_page.sequence, first_page.flags, 0, &lacing_of(packet.len()), packet));
    (new_first, paginate(secondary, headers.serial, first_page.sequence + 1))
}

fn lacing_of(len: usize) -> Vec<u8> {
    let mut lacing = vec![255u8; len / 255];
    lacing.push((len % 255) as u8);
    lacing
}

pub(crate) fn write_ogg_tags(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let mut file = File::open(path)?;
    let headers = read_headers(&mut file)?;
    let len = file.metadata()?.len();
    drop(file);
    if headers.pages[0].lacing().len() != lacing_of(headers.packets[0].len()).len() {
        return Err(unsupported("Ogg : la page d'identification porte d'autres paquets"));
    }
    let old_secondary = &headers.pages[1..];
    let contiguous = old_secondary.windows(2).all(|pair| pair[0].offset + pair[0].len == pair[1].offset);
    let old_len: u64 = old_secondary.iter().map(|page| page.len).sum();
    let paddable = matches!(headers.kind, Kind::Opus | Kind::Flac);

    if contiguous && !old_secondary.is_empty() && !options.force_rewrite {
        // Remplissage cherché pour retrouver exactement la taille et le nombre de pages.
        let size_with = |padding: usize| {
            let (first, secondary) = build_packets(&headers, tags, padding);
            let (new_first, pages) = header_pages(&headers, &first, &secondary);
            (new_first, pages)
        };
        let fits = |padding: usize| {
            let (new_first, pages) = size_with(padding);
            let total: u64 = pages.iter().map(|page| page.len() as u64).sum();
            let first_ok = new_first.as_ref().is_none_or(|page| page.len() as u64 == headers.pages[0].len);
            (total, pages.len() == old_secondary.len() && first_ok)
        };
        let mut chosen = None;
        let (base, _) = fits(0);
        if base <= old_len {
            let (mut low, mut high) = (0usize, if paddable { (old_len - base) as usize } else { 0 });
            // Plus grand remplissage dont les pages ne dépassent pas l'ancienne taille.
            while low < high {
                let middle = (low + high).div_ceil(2);
                if fits(middle).0 <= old_len { low = middle } else { high = middle - 1 }
            }
            if fits(low) == (old_len, true) {
                chosen = Some(low);
            }
        }
        if let Some(padding) = chosen {
            let (new_first, pages) = size_with(padding);
            let mut patches = vec![(old_secondary[0].offset, pages.concat())];
            if let Some(first) = new_first {
                patches.push((headers.pages[0].offset, first));
            }
            patch_in_place(path, &patches)?;
            return Ok(WriteOutcome::InPlace);
        }
    }

    let padding = if paddable { options.padding } else { 0 };
    let (first, secondary) = build_packets(&headers, tags, padding);
    let (new_first, pages) = header_pages(&headers, &first, &secondary);
    let shift = pages.len() as i64 - old_secondary.len() as i64;
    let header_offsets: Vec<u64> = headers.pages.iter().map(|page| page.offset).collect();
    let serial = headers.serial;
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        let mut reader = BufReader::with_capacity(1 << 20, original);
        let mut offset = 0u64;
        while offset < len {
            let Some(page) = read_page(&mut reader, offset)? else {
                // Octets hors pages en fin de fichier : recopiés.
                let rest = read_range(&mut reader, offset, len - offset)?;
                output.write_all(&rest)?;
                break;
            };
            offset += page.len;
            if page.serial == serial && header_offsets.contains(&page.offset) {
                if page.offset == header_offsets[0] {
                    match &new_first {
                        Some(first) => output.write_all(first)?,
                        None => output.write_all(&page.raw)?,
                    }
                } else if page.offset == header_offsets[1] {
                    for new_page in &pages {
                        output.write_all(new_page)?;
                    }
                }
                continue;
            }
            if page.serial == serial && shift != 0 && page.offset > header_offsets[0] {
                let sequence = (i64::from(page.sequence) + shift) as u32;
                output.write_all(&encode_page(serial, sequence, page.flags, page.granule, page.lacing(), page.body()))?;
            } else {
                output.write_all(&page.raw)?;
            }
        }
        Ok(())
    })?;
    Ok(WriteOutcome::Rewritten)
}
