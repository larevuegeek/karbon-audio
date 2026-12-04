//! Assemblage des paquets d'un flux logique Ogg, page par page, sur plusieurs pages si besoin.
//! Comme Symphonia : un trou dans les numéros de page, une continuation absente ou inattendue
//! abandonne le paquet incomplet ; les pages des autres flux sont ignorées.

use super::ogg_reader::{OggPage, OggReader};
use std::io;

/// Au-delà, un paquet en cours d'assemblage est abandonné (mémoire bornée).
const MAX_PACKET_LEN: usize = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OggStreamEvent {
    /// Page du flux suivi ; ses paquets complets sont disponibles.
    Page(OggPage),
    /// Nouvelle page BOS, à la position `offset` : début d'un maillon chaîné.
    Chained { offset: u64 },
    End,
}

pub(crate) struct OggPacketReader {
    pages: OggReader,
    serial: u32,
    last_sequence: Option<u32>,
    /// Paquet commencé sur une page précédente.
    partial: Vec<u8>,
    /// Paquets commencés sur une page précédente et terminés dans la dernière, bout à bout.
    data: Vec<u8>,
    /// Paquets terminés dans la dernière page : dans la page elle-même (sans copie) ou
    /// assemblés dans `data`.
    packets: Vec<PacketSpan>,
}

#[derive(Debug, Clone, Copy)]
struct PacketSpan {
    in_page: bool,
    start: usize,
    end: usize,
}

impl OggPacketReader {
    pub(crate) fn new(pages: OggReader, serial: u32) -> Self {
        Self {
            pages,
            serial,
            last_sequence: None,
            partial: Vec::new(),
            data: Vec::new(),
            packets: Vec::new(),
        }
    }

    pub(crate) fn pages(&mut self) -> &mut OggReader {
        &mut self.pages
    }

    pub(crate) fn into_pages(self) -> OggReader {
        self.pages
    }

    /// Reprend la lecture à `offset`, sans paquet en cours.
    pub(crate) fn reposition(&mut self, offset: u64, last_sequence: Option<u32>) -> io::Result<()> {
        self.pages.reposition(offset)?;
        self.last_sequence = last_sequence;
        self.partial.clear();
        self.data.clear();
        self.packets.clear();
        Ok(())
    }

    pub(crate) fn packet_count(&self) -> usize {
        self.packets.len()
    }

    /// Paquet `index` de la dernière page lue ; valable jusqu'à la lecture suivante.
    pub(crate) fn packet(&self, index: usize) -> &[u8] {
        let span = self.packets[index];
        if span.in_page {
            &self.pages.page_bytes()[span.start..span.end]
        } else {
            &self.data[span.start..span.end]
        }
    }

    /// Lit la prochaine page du flux suivi et en assemble les paquets terminés.
    pub(crate) fn next_page(&mut self) -> io::Result<OggStreamEvent> {
        self.data.clear();
        self.packets.clear();
        loop {
            let Some(page) = self.pages.next_page()? else {
                return Ok(OggStreamEvent::End);
            };
            let header = page.header;
            if header.first {
                return Ok(OggStreamEvent::Chained { offset: page.offset });
            }
            if header.serial != self.serial {
                continue;
            }
            if let Some(last) = self.last_sequence {
                // Page manquante ou désordonnée : le paquet commencé ne peut être complété.
                if header.sequence < last || header.sequence - last > 1 {
                    self.partial.clear();
                }
            }
            self.last_sequence = Some(header.sequence);
            if !header.continued {
                self.partial.clear();
            }
            let bytes = self.pages.page_bytes();
            let lacing = header.lacing(bytes);
            let body = header.body(bytes);
            // Continuation sans début connu : son premier paquet est inutilisable.
            let mut skip_first = header.continued && self.partial.is_empty();
            if skip_first && !lacing.iter().any(|&size| size < 255) {
                return Ok(OggStreamEvent::Page(page));
            }
            let body_offset = bytes.len() - body.len();
            let mut packet_start = 0;
            let mut position = 0;
            for &size in lacing {
                position += usize::from(size);
                if size == 255 {
                    continue;
                }
                let segment = &body[packet_start..position];
                let segment_start = packet_start;
                packet_start = position;
                if skip_first {
                    skip_first = false;
                    continue;
                }
                if self.partial.is_empty() {
                    self.packets.push(PacketSpan {
                        in_page: true,
                        start: body_offset + segment_start,
                        end: body_offset + position,
                    });
                } else {
                    let start = self.data.len();
                    self.data.extend_from_slice(&self.partial);
                    self.data.extend_from_slice(segment);
                    self.partial.clear();
                    self.packets.push(PacketSpan {
                        in_page: false,
                        start,
                        end: self.data.len(),
                    });
                }
            }
            if packet_start < body.len() {
                let rest = &body[packet_start..];
                if self.partial.len() + rest.len() > MAX_PACKET_LEN {
                    self.partial.clear();
                } else {
                    self.partial.extend_from_slice(rest);
                }
            }
            return Ok(OggStreamEvent::Page(page));
        }
    }
}
