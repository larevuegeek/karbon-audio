//! Lecture des pages d'un fichier Ogg : tampon par tranches, CRC vérifié, resynchronisation.
//! Une page corrompue est sautée : la recherche reprend à l'octet suivant sa signature.

use super::ogg_page::{OggPageCheck, OggPageHeader, check_ogg_page};
use crate::decoder::ReadSeek;
use crate::decoder::stream_input::STREAM_READ;
use crate::tags::{OggTagCollector, Tags};
use std::io::{self, SeekFrom};

/// Lecture séquentielle par tranches de 256 Kio : peu d'appels, adapté aux partages réseau.
pub(crate) const OGG_STREAM_CHUNK: usize = 256 << 10;
/// Lecture courte pendant la recherche d'une position.
pub(crate) const OGG_PROBE_CHUNK: usize = 16 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OggPage {
    pub header: OggPageHeader,
    /// Position de la page dans le fichier.
    pub offset: u64,
}

pub(crate) struct OggReader {
    source: Box<dyn ReadSeek>,
    file_len: u64,
    buffer: Vec<u8>,
    /// Début des octets non consommés dans `buffer`.
    start: usize,
    /// Position dans le fichier de `buffer[0]`.
    buffer_offset: u64,
    end_of_file: bool,
    chunk: usize,
    /// Flux au fil de l'eau : petites lectures.
    stream: bool,
    /// Début, dans `buffer`, de la dernière page rendue.
    page_start: usize,
    page_len: usize,
    /// Commentaires recueillis au passage des pages, et position de la page suivante à
    /// leur donner (une page relue après un retour en arrière n'est donnée qu'une fois).
    tags: Option<(OggTagCollector, u64)>,
}

impl OggReader {
    pub(crate) fn new(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        Self::with_stream(source, false)
    }

    /// `stream` : flux (radio, fichier en téléchargement), lu par petites tranches.
    pub(crate) fn with_stream(mut source: Box<dyn ReadSeek>, stream: bool) -> io::Result<Self> {
        let file_len = source.seek(SeekFrom::End(0))?;
        let mut reader = Self {
            source,
            file_len,
            buffer: Vec::with_capacity(OGG_STREAM_CHUNK),
            start: 0,
            buffer_offset: 0,
            end_of_file: false,
            chunk: if stream { STREAM_READ } else { OGG_STREAM_CHUNK },
            stream,
            page_start: 0,
            page_len: 0,
            tags: None,
        };
        reader.reposition(0)?;
        Ok(reader)
    }

    pub(crate) fn file_len(&self) -> u64 {
        self.file_len
    }

    /// Les recherches ne dépassent pas `end` : fin d'un maillon dans un fichier chaîné.
    pub(crate) fn set_end(&mut self, end: u64) {
        self.file_len = end;
    }

    pub(crate) fn set_chunk(&mut self, chunk: usize) {
        self.chunk = if self.stream { STREAM_READ } else { chunk };
    }

    pub(crate) fn is_stream(&self) -> bool {
        self.stream
    }

    /// Recueille les commentaires du premier flux audio des pages lues à partir de maintenant.
    pub(crate) fn collect_tags(&mut self) {
        self.tags = Some((OggTagCollector::default(), 0));
    }

    /// Commentaires recueillis depuis `collect_tags`, qui prend fin.
    pub(crate) fn take_tags(&mut self) -> Option<Tags> {
        self.tags.take().map(|(collector, _)| collector.finish())
    }

    pub(crate) fn reposition(&mut self, offset: u64) -> io::Result<()> {
        let offset = offset.min(self.file_len);
        // Position déjà présente dans le tampon : aucune lecture.
        if !self.buffer.is_empty()
            && offset >= self.buffer_offset
            && offset <= self.buffer_offset + self.buffer.len() as u64
        {
            self.start = (offset - self.buffer_offset) as usize;
            return Ok(());
        }
        self.source.seek(SeekFrom::Start(offset))?;
        self.buffer.clear();
        self.start = 0;
        self.buffer_offset = offset;
        self.end_of_file = offset >= self.file_len;
        self.page_len = 0;
        Ok(())
    }

    /// Ajoute une tranche au tampon ; renvoie `false` en fin de fichier.
    fn fill(&mut self) -> io::Result<bool> {
        if self.end_of_file {
            return Ok(false);
        }
        if self.start > 0 && self.start >= self.buffer.len() / 2 {
            self.buffer.drain(..self.start);
            self.buffer_offset += self.start as u64;
            self.start = 0;
            self.page_len = 0;
        }
        let filled = self.buffer.len();
        self.buffer.resize(filled + self.chunk, 0);
        let mut total = 0;
        while total < self.chunk {
            match self.source.read(&mut self.buffer[filled + total..]) {
                Ok(0) => {
                    self.end_of_file = true;
                    break;
                }
                Ok(count) => total += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    self.buffer.truncate(filled + total);
                    return Err(error);
                }
            }
        }
        self.buffer.truncate(filled + total);
        Ok(total > 0)
    }

    /// Page valide suivante, ou `None` en fin de fichier.
    pub(crate) fn next_page(&mut self) -> io::Result<Option<OggPage>> {
        loop {
            if self.buffer.len() - self.start < 4 {
                if !self.fill()? {
                    self.start = self.buffer.len();
                    return Ok(None);
                }
                continue;
            }
            if &self.buffer[self.start..self.start + 4] != b"OggS" {
                match self.buffer[self.start + 1..]
                    .windows(4)
                    .position(|window| window == b"OggS")
                {
                    Some(found) => self.start += 1 + found,
                    None => {
                        // Garder trois octets : ils peuvent commencer une signature.
                        self.start = self.buffer.len() - 3;
                        if !self.fill()? {
                            self.start = self.buffer.len();
                            return Ok(None);
                        }
                    }
                }
                continue;
            }
            match check_ogg_page(&self.buffer[self.start..]) {
                OggPageCheck::Valid(header) => {
                    let offset = self.buffer_offset + self.start as u64;
                    self.page_start = self.start;
                    self.page_len = header.length;
                    self.start += header.length;
                    if let Some((collector, next)) = &mut self.tags
                        && offset >= *next
                        && !collector.is_done()
                    {
                        let bytes = &self.buffer[self.page_start..self.page_start + self.page_len];
                        collector.page(header.first, header.continued, header.serial, header.lacing(bytes), header.body(bytes));
                        *next = offset + header.length as u64;
                    }
                    return Ok(Some(OggPage { header, offset }));
                }
                OggPageCheck::Incomplete(_) => {
                    if !self.fill()? {
                        // Page tronquée en fin de fichier : chercher plus loin.
                        self.start += 1;
                    }
                }
                OggPageCheck::Invalid => self.start += 1,
            }
        }
    }

    /// Octets de la dernière page rendue par `next_page`.
    pub(crate) fn page_bytes(&self) -> &[u8] {
        &self.buffer[self.page_start..self.page_start + self.page_len]
    }
}

#[cfg(test)]
#[path = "ogg_reader_tests.rs"]
mod tests;
