//! Tags des fichiers à commentaires Vorbis. FLAC natif : blocs de métadonnées après `fLaC`
//! (VORBIS_COMMENT lu, PICTURE noté sans charger l'image). Ogg : paquet de commentaires
//! du premier flux audio reconnu (Vorbis, Opus, Speex), ou blocs de métadonnées d'Ogg FLAC.

use super::vorbis_comment::{parse_flac_picture, parse_vorbis_comment};
use crate::tags::tag_model::{Picture, Tags};
use std::io::{self, Read, Seek, SeekFrom};

/// Blocs de commentaires plus grands ignorés.
const MAX_BLOCK: usize = 16 << 20;
/// Longueur lue au plus pour l'en-tête d'un bloc PICTURE.
const PICTURE_PREFIX: usize = 4096;
/// Pages Ogg parcourues au plus pour trouver les commentaires.
const MAX_PAGES: usize = 4096;
/// Paquet Ogg le plus grand accepté (images en base64 comprises).
const MAX_PACKET: usize = 64 << 20;

/// Commentaires et images, réunis à la fin (les images peuvent précéder les commentaires).
#[derive(Default)]
struct Collected {
    comments: Option<Tags>,
    pictures: Vec<Picture>,
}

impl Collected {
    fn comments(&mut self, tags: Tags) {
        match &mut self.comments {
            Some(first) => first.merge_missing(tags),
            None => self.comments = Some(tags),
        }
    }

    fn finish(self) -> Tags {
        let mut tags = self.comments.unwrap_or_default();
        let mut pictures = self.pictures;
        pictures.append(&mut tags.pictures);
        tags.pictures = pictures;
        tags
    }
}

/// Blocs FLAC à partir de `start` (signature `fLaC`).
pub(crate) fn read_flac_tags(source: &mut (impl Read + Seek), start: u64) -> io::Result<Tags> {
    let mut collected = Collected::default();
    let mut magic = [0u8; 4];
    source.seek(SeekFrom::Start(start))?;
    if source.read_exact(&mut magic).is_err() || &magic != b"fLaC" {
        return Ok(Tags::default());
    }
    let mut position = start + 4;
    for _ in 0..4096 {
        let mut header = [0u8; 4];
        source.seek(SeekFrom::Start(position))?;
        if source.read_exact(&mut header).is_err() {
            break;
        }
        let last = header[0] & 0x80 != 0;
        let kind = header[0] & 0x7F;
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
        let content = position + 4;
        match kind {
            4 if len <= MAX_BLOCK => {
                let mut block = vec![0u8; len];
                source.read_exact(&mut block)?;
                collected.comments(parse_vorbis_comment(&block));
            }
            6 => {
                let mut prefix = vec![0u8; len.min(PICTURE_PREFIX)];
                source.read_exact(&mut prefix)?;
                collected.pictures.extend(parse_flac_picture(&prefix, Some(content), len));
            }
            127 => break,
            _ => {}
        }
        position = content + len as u64;
        if last {
            break;
        }
    }
    Ok(collected.finish())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OggKind {
    Vorbis,
    Opus,
    Speex,
    Flac,
}

fn ogg_kind(packet: &[u8]) -> Option<OggKind> {
    if packet.starts_with(b"\x01vorbis") {
        Some(OggKind::Vorbis)
    } else if packet.starts_with(b"OpusHead") {
        Some(OggKind::Opus)
    } else if packet.starts_with(b"Speex   ") {
        Some(OggKind::Speex)
    } else if packet.starts_with(b"\x7FFLAC") {
        Some(OggKind::Flac)
    } else {
        None
    }
}

/// Paquet `index` du flux ; vrai quand la lecture est finie.
fn ogg_packet(kind: OggKind, index: usize, packet: &[u8], collected: &mut Collected) -> bool {
    match kind {
        OggKind::Vorbis | OggKind::Opus | OggKind::Speex => {
            if index < 1 {
                return false;
            }
            let comments = match kind {
                OggKind::Vorbis => packet.strip_prefix(b"\x03vorbis"),
                OggKind::Opus => packet.strip_prefix(b"OpusTags"),
                _ => Some(packet),
            };
            collected.comments(comments.map(parse_vorbis_comment).unwrap_or_default());
            true
        }
        OggKind::Flac => {
            // Paquet 0 : en-tête de correspondance et STREAMINFO ; puis un bloc par paquet.
            if index == 0 {
                return false;
            }
            let Some(&head) = packet.first() else { return true };
            if head == 0xFF {
                return true; // Première trame audio.
            }
            let block = packet.get(4..).unwrap_or(&[]);
            match head & 0x7F {
                4 => collected.comments(parse_vorbis_comment(block)),
                6 => collected.pictures.extend(parse_flac_picture(block, None, block.len())),
                _ => {}
            }
            head & 0x80 != 0
        }
    }
}

/// Commentaires du premier flux audio reconnu, assemblés à mesure que les pages arrivent.
#[derive(Default)]
pub(crate) struct OggTagCollector {
    collected: Collected,
    target: Option<(u32, OggKind)>,
    partial: Vec<u8>,
    index: usize,
    done: bool,
}

impl OggTagCollector {
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// Page d'un autre flux : son contenu n'a pas à être lu.
    fn ignores(&self, serial: u32) -> bool {
        self.target.is_some_and(|(wanted, _)| wanted != serial)
    }

    /// Ajoute une page : début de flux (BOS), continuation, numéro de série, tailles des
    /// segments et contenu.
    pub(crate) fn page(&mut self, first: bool, continued: bool, serial: u32, lacing: &[u8], body: &[u8]) {
        if self.done || self.ignores(serial) {
            return;
        }
        if self.target.is_none() {
            if !first {
                // Plus aucun début de flux : aucun flux audio reconnu.
                self.done = true;
                return;
            }
            match ogg_kind(body) {
                Some(kind) => self.target = Some((serial, kind)),
                None => return,
            }
        }
        let Some((_, kind)) = self.target else { return };
        if !continued {
            self.partial.clear();
        }
        let mut start = 0;
        for &size in lacing {
            let end = (start + usize::from(size)).min(body.len());
            self.partial.extend_from_slice(&body[start..end]);
            start = end;
            if size < 255 {
                let packet = std::mem::take(&mut self.partial);
                if ogg_packet(kind, self.index, &packet, &mut self.collected) {
                    self.done = true;
                    return;
                }
                self.index += 1;
            }
        }
        if self.partial.len() > MAX_PACKET {
            self.done = true;
        }
    }

    pub(crate) fn finish(self) -> Tags {
        self.collected.finish()
    }
}

/// Commentaires du premier flux audio d'un fichier Ogg.
pub(crate) fn read_ogg_tags(source: &mut (impl Read + Seek), start: u64) -> io::Result<Tags> {
    let mut collector = OggTagCollector::default();
    let mut position = start;
    for _ in 0..MAX_PAGES {
        let mut header = [0u8; 27];
        source.seek(SeekFrom::Start(position))?;
        if source.read_exact(&mut header).is_err() || &header[..4] != b"OggS" {
            break;
        }
        let flags = header[5];
        let serial = u32::from_le_bytes(header[14..18].try_into().unwrap());
        let mut lacing = vec![0u8; usize::from(header[26])];
        source.read_exact(&mut lacing)?;
        let body_len: usize = lacing.iter().map(|&size| usize::from(size)).sum();
        position += 27 + lacing.len() as u64 + body_len as u64;
        if collector.ignores(serial) {
            continue;
        }
        let mut body = vec![0u8; body_len];
        source.read_exact(&mut body)?;
        collector.page(flags & 0x02 != 0, flags & 0x01 != 0, serial, &lacing, &body);
        if collector.is_done() {
            break;
        }
    }
    Ok(collector.finish())
}
