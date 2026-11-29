//! Lecture d'un flux AC-3 / E-AC-3 brut, ou contenu dans le chunk `data` d'un WAVE
//! (format 0x2000, ou rafales IEC 61937 « SPDIF » dans du PCM 16 bits) : recherche du mot de
//! synchronisation (ordre des octets normal ou inversé par mots de 16 bits), vérification
//! des CRC, regroupement des sous-flux dépendants E-AC-3 en unités d'accès et
//! resynchronisation sur les octets parasites (préambules SPDIF, bourrage, trames abîmées).

use super::ac3_crc::frame_crc_ok;
use super::ac3_header::{Ac3Header, SYNC_HEADER_LEN, parse_sync_header};
use crate::decoder::{ReadSeek, invalid_data};
use std::io::{self, SeekFrom};

const CHUNK: usize = 64 * 1024;
/// Octets examinés à l'ouverture pour trouver une première trame valide.
const PROBE_LIMIT: u64 = 256 * 1024;

/// Unité d'accès lue : position dans le fichier et état de ses CRC.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnitInfo {
    pub offset: u64,
    pub header: Ac3Header,
    /// CRC faux ou trame tronquée : l'unité doit être masquée, pas décodée.
    pub damaged: bool,
}

pub(crate) struct Ac3StreamReader {
    source: Box<dyn ReadSeek>,
    data_start: u64,
    data_end: u64,
    buffer: Vec<u8>,
    /// Position dans le fichier de `buffer[0]`.
    buffer_offset: u64,
    cursor: usize,
    swapped: bool,
    unit: Vec<u8>,
}

fn read_full(source: &mut dyn ReadSeek, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Copie `input` dans `output` en rétablissant l'ordre big-endian si besoin.
fn copy_ordered(input: &[u8], output: &mut [u8], swapped: bool) {
    if swapped {
        for (target, pair) in output.chunks_exact_mut(2).zip(input.chunks_exact(2)) {
            target[0] = pair[1];
            target[1] = pair[0];
        }
    } else {
        output.copy_from_slice(input);
    }
}

impl Ac3StreamReader {
    /// Flux occupant `[data_start, data_end)` de la source.
    pub(crate) fn open(source: Box<dyn ReadSeek>, data_start: u64, data_end: u64) -> io::Result<Self> {
        if data_end <= data_start {
            return Err(invalid_data("Flux AC-3 vide"));
        }
        let mut reader = Self {
            source,
            data_start,
            data_end,
            buffer: Vec::with_capacity(CHUNK * 2),
            buffer_offset: data_start,
            cursor: 0,
            swapped: false,
            unit: Vec::with_capacity(8192),
        };
        reader.detect_byte_order()?;
        reader.reposition(data_start)?;
        Ok(reader)
    }

    pub(crate) fn data_start(&self) -> u64 {
        self.data_start
    }

    /// Ordre des octets de la première trame dont le CRC est juste.
    fn detect_byte_order(&mut self) -> io::Result<()> {
        self.reposition(self.data_start)?;
        let limit = (self.data_end - self.data_start).min(PROBE_LIMIT) as usize;
        self.fill(limit)?;
        let window = &self.buffer[..self.buffer.len().min(limit)];
        let mut frame = Vec::new();
        for position in 0..window.len().saturating_sub(SYNC_HEADER_LEN) {
            for swapped in [false, true] {
                let mut head = [0u8; SYNC_HEADER_LEN];
                if swapped && position % 2 != 0 {
                    continue;
                }
                copy_ordered(&window[position..position + SYNC_HEADER_LEN], &mut head, swapped);
                let Some(header) = parse_sync_header(&head) else { continue };
                let Some(bytes) = window.get(position..position + header.frame_len) else { continue };
                frame.resize(header.frame_len, 0);
                copy_ordered(bytes, &mut frame, swapped);
                if frame_crc_ok(&frame, header.eac3) {
                    self.swapped = swapped;
                    return Ok(());
                }
            }
        }
        Err(invalid_data("Aucune trame AC-3 valide au début du flux"))
    }

    /// Repart de la position `offset` du fichier.
    pub(crate) fn reposition(&mut self, offset: u64) -> io::Result<()> {
        self.source.seek(SeekFrom::Start(offset))?;
        self.buffer.clear();
        self.buffer_offset = offset;
        self.cursor = 0;
        Ok(())
    }

    /// Garantit `needed` octets après le curseur, si le flux les contient.
    fn fill(&mut self, needed: usize) -> io::Result<bool> {
        if self.buffer.len() - self.cursor >= needed {
            return Ok(true);
        }
        if self.cursor > 0 {
            self.buffer.drain(..self.cursor);
            self.buffer_offset += self.cursor as u64;
            self.cursor = 0;
        }
        let end = self.buffer_offset + self.buffer.len() as u64;
        let available = self.data_end.saturating_sub(end) as usize;
        let wanted = (needed - self.buffer.len()).max(CHUNK).min(available);
        if wanted > 0 {
            let length = self.buffer.len();
            self.buffer.resize(length + wanted, 0);
            let read = read_full(self.source.as_mut(), &mut self.buffer[length..])?;
            self.buffer.truncate(length + read);
        }
        Ok(self.buffer.len() - self.cursor >= needed)
    }

    /// En-tête au curseur, sans le consommer.
    fn header_here(&self) -> Option<Ac3Header> {
        let bytes = self.buffer.get(self.cursor..self.cursor + SYNC_HEADER_LEN)?;
        let mut head = [0u8; SYNC_HEADER_LEN];
        copy_ordered(bytes, &mut head, self.swapped);
        parse_sync_header(&head)
    }

    /// Pas de recherche : un octet, ou un mot de 16 bits si l'ordre est inversé.
    fn step(&self) -> usize {
        if self.swapped { 2 } else { 1 }
    }

    /// Avance jusqu'au prochain mot de synchronisation plausible.
    fn find_sync(&mut self) -> io::Result<Option<Ac3Header>> {
        let step = self.step();
        loop {
            if !self.fill(SYNC_HEADER_LEN)? {
                self.cursor = self.buffer.len() - (self.buffer.len() - self.cursor) % step;
                return Ok(None);
            }
            if let Some(header) = self.header_here() {
                return Ok(Some(header));
            }
            let from = (self.cursor + step).min(self.buffer.len());
            let rest = &self.buffer[from..];
            let next = if self.swapped {
                rest.chunks_exact(2).position(|pair| pair[0] == 0x77).map(|index| from + 2 * index)
            } else {
                rest.iter().position(|&byte| byte == 0x0B).map(|index| from + index)
            };
            self.cursor = next.unwrap_or(from + rest.len() / step * step);
        }
    }

    /// Lit la trame au curseur dans `unit` (à partir de `at`) ; renvoie (complète, CRC juste).
    fn take_frame(&mut self, header: &Ac3Header, at: usize) -> io::Result<(bool, bool)> {
        let complete = self.fill(header.frame_len)?;
        let length = header.frame_len.min(self.buffer.len() - self.cursor) & !1;
        self.unit.resize(at + header.frame_len, 0);
        copy_ordered(
            &self.buffer[self.cursor..self.cursor + length],
            &mut self.unit[at..at + length],
            self.swapped,
        );
        self.unit[at + length..].fill(0);
        let crc = complete && frame_crc_ok(&self.unit[at..at + header.frame_len], header.eac3);
        self.cursor += length.max(1);
        Ok((complete, crc))
    }

    /// Unité d'accès suivante : trame indépendante et ses dépendants. Une trame au CRC faux
    /// n'est retenue que si une synchronisation la suit (sinon : faux départ, on avance).
    pub(crate) fn next_unit(&mut self) -> io::Result<Option<(UnitInfo, &[u8])>> {
        loop {
            let Some(header) = self.find_sync()? else {
                return Ok(None);
            };
            let offset = self.buffer_offset + self.cursor as u64;
            if header.stream_type == 1 || (header.eac3 && header.substream_id != 0 && header.stream_type != 1) {
                // Dépendant orphelin ou autre programme : ignoré.
                self.skip_frame_or_byte(&header)?;
                continue;
            }
            let (complete, crc) = self.take_frame(&header, 0)?;
            if !complete {
                // Dernière trame tronquée : masquée, pour garder la durée.
                return Ok(Some((UnitInfo { offset, header, damaged: true }, &self.unit[..])));
            }
            if !crc {
                let followed = self.fill(SYNC_HEADER_LEN)? && self.header_here().is_some();
                if !followed && self.fill(1)? {
                    // Faux départ : reprendre juste après le mot de synchronisation.
                    let resume = offset + self.step() as u64;
                    if resume >= self.buffer_offset {
                        self.cursor = (resume - self.buffer_offset) as usize;
                    } else {
                        self.reposition(resume)?;
                    }
                    continue;
                }
            }
            let mut damaged = !crc;
            let mut length = header.frame_len;
            // Sous-flux dépendants et autres programmes E-AC-3 qui suivent (un cœur AC-3
            // peut aussi porter des dépendants E-AC-3, cas du 7.1).
            while self.fill(SYNC_HEADER_LEN)? {
                let Some(next) = self.header_here() else { break };
                if !next.eac3 || (next.stream_type != 1 && next.substream_id == 0) {
                    break;
                }
                let (complete, crc) = self.take_frame(&next, length)?;
                damaged |= !complete || !crc;
                length += next.frame_len;
                if !complete {
                    break;
                }
            }
            return Ok(Some((UnitInfo { offset, header, damaged }, &self.unit[..length])));
        }
    }

    fn skip_frame_or_byte(&mut self, header: &Ac3Header) -> io::Result<()> {
        if self.fill(header.frame_len)? {
            self.cursor += header.frame_len;
        } else {
            self.cursor += self.step();
        }
        Ok(())
    }

    /// En-tête de la prochaine unité sans la décoder (recherche rapide pour le déplacement).
    pub(crate) fn skip_unit(&mut self) -> io::Result<Option<(u64, Ac3Header)>> {
        loop {
            let Some(header) = self.find_sync()? else {
                return Ok(None);
            };
            let offset = self.buffer_offset + self.cursor as u64;
            let dependent = header.stream_type == 1 || (header.eac3 && header.substream_id != 0);
            if self.fill(header.frame_len)? {
                self.cursor += header.frame_len;
            } else {
                self.cursor = self.buffer.len();
            }
            if !dependent {
                return Ok(Some((offset, header)));
            }
        }
    }
}

#[cfg(test)]
#[path = "ac3_stream_reader_tests.rs"]
mod tests;
