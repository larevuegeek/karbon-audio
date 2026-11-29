//! Lecture des paquets d'un flux DTS dans une plage d'octets (fichier `.dts` brut, chunk
//! data d'un WAVE ou d'un conteneur DTS-HD) : synchronisation, saut des octets parasites et
//! du bourrage nul, conversion en flux 16 bits gros-boutiste. Un paquet est une trame Core
//! suivie de son sous-flux d'extension DTS-HD (aligné sur 4 octets), ou un sous-flux seul
//! pour un flux sans Core (DTS-HD Master Audio sans Core) ; les sous-flux d'index supérieur
//! qui suivent sont sautés.

use crate::decoder::{ReadSeek, unsupported};
use crate::source::codec::dts::{
    DTS_EXSS_SYNC, DtsPacking, DtsSequence, dts_extension_substream_size, find_dts_frame_sequence,
    read_dts_frame_info,
};
use std::io::{self, Read, Seek, SeekFrom};

const BUFFER_LEN: usize = 64 * 1024;
/// Paquet le plus long : trame Core (16 ko) et sous-flux de taille sur 20 bits (1 Mo).
const MAX_PACKET_LEN: usize = 16 * 1024 + (1 << 20) + 16;
/// Octets lus pour reconnaître le début du flux.
const PROBE_LEN: usize = 64 * 1024;
/// En-tête nécessaire pour valider une trame.
const HEADER_LEN: usize = 24;
/// Sous-flux consécutifs exigés pour reconnaître un flux sans Core.
const EXSS_SEQUENCE: usize = 3;

/// Paquet repéré dans le flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameMark {
    /// Position du premier octet du paquet dans la source.
    pub offset: u64,
    /// Octets du paquet dans la source (trame Core et sous-flux qui la suivent).
    pub length: u64,
    /// Échantillons de la trame Core (0 pour un sous-flux seul).
    pub samples: u32,
    pub sample_rate: u32,
}

pub(super) struct DtsStream {
    source: Box<dyn ReadSeek>,
    end: u64,
    packing: DtsPacking,
    /// Flux de sous-flux d'extension seuls.
    exss_only: bool,
    buffer: Vec<u8>,
    /// Position dans la source de `buffer[0]`.
    buffer_offset: u64,
    head: usize,
    filled: usize,
    /// Paquet courant normalisé.
    frame: Vec<u8>,
    frame_len: usize,
}

/// Premier sous-flux d'une suite de `EXSS_SEQUENCE` sous-flux contigus (ou du seul sous-flux
/// d'une fenêtre qui contient tout le flux).
fn find_exss_sequence(window: &[u8], whole: bool) -> Option<usize> {
    (0..window.len().saturating_sub(16)).find(|&start| {
        let mut position = start;
        for count in 0..EXSS_SEQUENCE {
            match window
                .get(position..)
                .and_then(dts_extension_substream_size)
            {
                Some(size) => position += size,
                None => return whole && count > 0 && position >= window.len(),
            }
        }
        true
    })
}

impl DtsStream {
    /// Ouvre le flux contenu dans `start..end` ; renvoie aussi la position du premier paquet.
    pub(super) fn open(
        mut source: Box<dyn ReadSeek>,
        start: u64,
        end: u64,
    ) -> io::Result<(Self, u64)> {
        source.seek(SeekFrom::Start(start))?;
        let mut window = Vec::new();
        let probe = (end.saturating_sub(start)).min(PROBE_LEN as u64);
        (&mut source).take(probe).read_to_end(&mut window)?;
        let whole = window.len() as u64 == end.saturating_sub(start);
        let found = match find_dts_frame_sequence(&window, window.len()) {
            DtsSequence::Found { offset, packing } => Some((offset, packing, false)),
            // Flux trop court pour quatre trames : la première trame valide suffit.
            DtsSequence::NeedMoreData { .. } if whole => (0..window.len()).find_map(|offset| {
                read_dts_frame_info(&window[offset..]).map(|info| (offset, info.packing, false))
            }),
            _ => None,
        };
        let found = found.or_else(|| {
            find_exss_sequence(&window, whole).map(|offset| (offset, DtsPacking::Be16, true))
        });
        let Some((offset, packing, exss_only)) = found else {
            return Err(unsupported("Aucune trame DTS reconnue"));
        };
        let first = start + offset as u64;
        let mut stream = Self {
            source,
            end,
            packing,
            exss_only,
            buffer: vec![0; BUFFER_LEN],
            buffer_offset: first,
            head: 0,
            filled: 0,
            frame: Vec::new(),
            frame_len: 0,
        };
        stream.reposition(first)?;
        Ok((stream, first))
    }

    pub(super) fn reposition(&mut self, offset: u64) -> io::Result<()> {
        self.source.seek(SeekFrom::Start(offset))?;
        self.buffer_offset = offset;
        self.head = 0;
        self.filled = 0;
        Ok(())
    }

    /// Garantit `count` octets après `head` si la plage les contient ; renvoie le disponible.
    fn ensure(&mut self, count: usize) -> io::Result<usize> {
        if self.filled - self.head >= count {
            return Ok(self.filled - self.head);
        }
        if self.head > 0 {
            self.buffer.copy_within(self.head..self.filled, 0);
            self.buffer_offset += self.head as u64;
            self.filled -= self.head;
            self.head = 0;
        }
        if count > self.buffer.len() {
            self.buffer.resize(count.min(MAX_PACKET_LEN), 0);
        }
        while self.filled < count.min(self.buffer.len()) {
            let position = self.buffer_offset + self.filled as u64;
            let room = (self.buffer.len() - self.filled) as u64;
            let wanted = room.min(self.end.saturating_sub(position)) as usize;
            if wanted == 0 {
                break;
            }
            match self
                .source
                .read(&mut self.buffer[self.filled..self.filled + wanted])
            {
                Ok(0) => break,
                Ok(read) => self.filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(self.filled - self.head)
    }

    /// Taille d'un sous-flux d'extension à `head + at`, s'il y en a un entier dans la plage.
    fn exss_at(&mut self, at: usize) -> io::Result<Option<usize>> {
        if self.ensure(at + 16)? < at + 16 {
            return Ok(None);
        }
        let Some(size) = dts_extension_substream_size(&self.buffer[self.head + at..self.filled])
        else {
            return Ok(None);
        };
        Ok((self.ensure(at + size)? >= at + size).then_some(size))
    }

    /// Paquet suivant, normalisé dans `frame_data`. `None` en fin de flux (un paquet tronqué
    /// en fin de plage est abandonné). Avec `normalize` faux, le paquet est seulement repéré.
    pub(super) fn next_frame(&mut self, normalize: bool) -> io::Result<Option<FrameMark>> {
        loop {
            let available = self.ensure(HEADER_LEN)?;
            if available < HEADER_LEN {
                // Un dernier sous-flux seul peut être plus court qu'un en-tête Core.
                if !(self.exss_only && available >= 16) {
                    return Ok(None);
                }
            }
            let offset = self.buffer_offset + self.head as u64;
            if self.exss_only {
                if let Some(size) = self.exss_at(0)? {
                    if normalize {
                        self.store(size);
                    }
                    self.head += size;
                    return Ok(Some(FrameMark {
                        offset,
                        length: size as u64,
                        samples: 0,
                        sample_rate: 0,
                    }));
                }
            } else {
                let bytes = &self.buffer[self.head..self.filled];
                if let Some(info) =
                    read_dts_frame_info(bytes).filter(|info| info.packing == self.packing)
                {
                    let available = self.ensure(info.container_len)?;
                    let mut length = info.container_len;
                    if available < length {
                        // Dernière trame tronquée par la fin de la plage : rendue telle quelle
                        // (16 bits gros-boutiste), le décodeur en tire ce qu'elle contient.
                        let at_end = self.buffer_offset + self.filled as u64 >= self.end;
                        if !(at_end && self.packing == DtsPacking::Be16) {
                            return Ok(None);
                        }
                        length = available;
                    }
                    if self.packing == DtsPacking::Be16 && length == info.container_len {
                        // Sous-flux d'extension après la trame, aligné sur 4 octets.
                        let aligned = info.container_len.div_ceil(4) * 4;
                        if let Some(size) = self.exss_at(aligned)? {
                            length = aligned + size;
                        }
                    }
                    if normalize {
                        if self.packing == DtsPacking::Be16 {
                            self.store(length);
                        } else {
                            let container = &self.buffer[self.head..self.head + length];
                            self.frame.resize(length + 8, 0);
                            self.frame_len = self.packing.normalize(container, &mut self.frame);
                        }
                    }
                    self.head += length;
                    // Sous-flux d'index supérieur : sautés.
                    while self.packing == DtsPacking::Be16 {
                        match self.exss_at(0)? {
                            Some(size) => self.head += size,
                            None => break,
                        }
                    }
                    return Ok(Some(FrameMark {
                        offset,
                        length: self.buffer_offset + self.head as u64 - offset,
                        samples: info.samples,
                        sample_rate: info.sample_rate,
                    }));
                }
                // Sous-flux d'extension isolé (sans trame Core) : sauté.
                if self.packing == DtsPacking::Be16
                    && let Some(size) = self.exss_at(0)?
                {
                    self.head += size;
                    continue;
                }
            }
            // Recherche du prochain octet de synchronisation plausible.
            let bytes = &self.buffer[self.head + 1..self.filled];
            let lead = self.sync_lead();
            self.head += 1 + bytes
                .iter()
                .position(|&byte| byte == lead)
                .unwrap_or(bytes.len());
        }
    }

    /// Copie le paquet de `length` octets (déjà gros-boutiste 16 bits) dans `frame`.
    fn store(&mut self, length: usize) {
        if self.frame.len() < length + 8 {
            self.frame.resize(length + 8, 0);
        }
        self.frame[..length].copy_from_slice(&self.buffer[self.head..self.head + length]);
        self.frame_len = length;
    }

    /// Paquet valide commençant exactement à `offset`, sans changer la position de lecture
    /// utile : l'appelant repositionne ensuite le flux.
    pub(super) fn frame_at(&mut self, offset: u64) -> io::Result<Option<FrameMark>> {
        if offset >= self.end {
            return Ok(None);
        }
        self.reposition(offset)?;
        if self.exss_only {
            return Ok(self.exss_at(0)?.map(|size| FrameMark {
                offset,
                length: size as u64,
                samples: 0,
                sample_rate: 0,
            }));
        }
        if self.ensure(HEADER_LEN)? < HEADER_LEN {
            return Ok(None);
        }
        let bytes = &self.buffer[self.head..self.filled];
        Ok(read_dts_frame_info(bytes)
            .filter(|info| info.packing == self.packing)
            .map(|info| FrameMark {
                offset,
                length: info.container_len as u64,
                samples: info.samples,
                sample_rate: info.sample_rate,
            }))
    }

    /// Reprend la recherche de synchronisation un octet après le paquet commençant à `offset`.
    pub(super) fn resync_after(&mut self, offset: u64) -> io::Result<()> {
        self.reposition(offset + 1)
    }

    /// Paquet normalisé lu par le dernier `next_frame(true)`.
    pub(super) fn frame_data(&self) -> &[u8] {
        &self.frame[..self.frame_len]
    }

    /// Flux sans trame Core.
    #[cfg(test)]
    pub(super) fn is_exss_only(&self) -> bool {
        self.exss_only
    }

    fn sync_lead(&self) -> u8 {
        if self.exss_only {
            return DTS_EXSS_SYNC[0];
        }
        match self.packing {
            DtsPacking::Be16 => 0x7F,
            DtsPacking::Le16 => 0xFE,
            DtsPacking::Be14 => 0x1F,
            DtsPacking::Le14 => 0xFF,
        }
    }
}

#[cfg(test)]
#[path = "dts_stream_tests.rs"]
mod tests;
