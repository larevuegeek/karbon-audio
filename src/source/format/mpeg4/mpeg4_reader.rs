//! Lecteur de conteneur MPEG-4 / ISO BMFF (.m4a, .m4b, .mp4) : paquets de la piste audio.
//!
//! Les boxes de premier niveau sont parcourues par sauts (en-têtes seuls) : `moov` peut se
//! trouver après `mdat`. `moov` et chaque `moof` sont chargés en mémoire dans un budget
//! borné ; les paquets sont lus par tranches d'1 Mio et rendus sans copie ni allocation.

use super::mpeg4_sample_table::{SampleCursor, SampleInfo};
use super::mpeg4_track::{Mpeg4Track, append_fragment, read_audio_track};
use crate::decoder::{ReadSeek, invalid_data, unsupported};
use std::io::{self, Read, SeekFrom};

/// Taille maximale de `moov` chargée en mémoire (tables d'un livre audio de plusieurs jours).
const MAX_MOOV: u64 = 256 << 20;
/// Taille maximale d'un `moof`.
const MAX_MOOF: u64 = 64 << 20;
/// Lecture séquentielle des paquets par tranches.
const STREAM_CHUNK: usize = 1 << 20;
/// Boxes de premier niveau examinées au plus (fichiers fragmentés compris).
const MAX_TOP_LEVEL_BOXES: usize = 1 << 20;
/// Échantillons au plus dans une piste fragmentée (plusieurs centaines d'heures d'AAC).
const MAX_FRAGMENT_SAMPLES: u32 = 1 << 26;

/// Paquet de la piste, emprunté au tampon de lecture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mpeg4Packet<'a> {
    #[allow(dead_code)] // lu par les tests
    pub index: u32,
    /// Début et durée, en unités de la piste.
    pub time: u64,
    pub duration: u32,
    pub data: &'a [u8],
}

pub(crate) struct Mpeg4Reader {
    source: Box<dyn ReadSeek>,
    file_len: u64,
    track: Mpeg4Track,
    cursor: SampleCursor,
    buffer: Vec<u8>,
    /// Position dans le fichier de `buffer[0]`.
    buffer_offset: u64,
    /// Position courante de `source`, pour éviter les déplacements inutiles.
    source_position: u64,
}

/// En-tête d'une box de premier niveau : (type, début du contenu, fin).
fn read_top_level(
    source: &mut dyn ReadSeek,
    position: u64,
    file_len: u64,
) -> io::Result<Option<([u8; 4], u64, u64)>> {
    if file_len - position < 8 {
        return Ok(None);
    }
    source.seek(SeekFrom::Start(position))?;
    let mut header = [0u8; 16];
    let available = (file_len - position).min(16) as usize;
    source.read_exact(&mut header[..available])?;
    let kind: [u8; 4] = header[4..8].try_into().unwrap();
    let (size, header_len) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
        0 => (file_len - position, 8),
        1 if available == 16 => (u64::from_be_bytes(header[8..16].try_into().unwrap()), 16),
        1 => return Ok(None),
        size => (u64::from(size), 8),
    };
    if size < header_len {
        return Ok(None);
    }
    // Box tronquée (fichier coupé) : bornée à la fin du fichier.
    let end = position.saturating_add(size).min(file_len);
    Ok(Some((kind, position + header_len, end)))
}

fn read_range(
    source: &mut dyn ReadSeek,
    start: u64,
    end: u64,
    buffer: &mut Vec<u8>,
) -> io::Result<()> {
    source.seek(SeekFrom::Start(start))?;
    buffer.clear();
    source.take(end - start).read_to_end(buffer)?;
    if (buffer.len() as u64) < end - start {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Box MPEG-4 tronquée",
        ));
    }
    Ok(())
}

impl Mpeg4Reader {
    pub(crate) fn open(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let file_len = source.seek(SeekFrom::End(0))?;
        let mut moov = None;
        let mut moofs = Vec::new();
        let mut position = 0;
        for _ in 0..MAX_TOP_LEVEL_BOXES {
            let Some((kind, content, end)) = read_top_level(source.as_mut(), position, file_len)?
            else {
                break;
            };
            match &kind {
                b"moov" if moov.is_none() => moov = Some((content, end)),
                b"moof" => moofs.push((position, content, end)),
                _ => {}
            }
            position = end;
        }
        let Some((start, end)) = moov else {
            return Err(invalid_data("Box moov MPEG-4 absente"));
        };
        if end - start > MAX_MOOV {
            return Err(unsupported("Box moov MPEG-4 trop grande"));
        }
        let mut bytes = Vec::new();
        read_range(source.as_mut(), start, end, &mut bytes)?;
        let mut track = read_audio_track(&bytes)?;

        if track.fragments.is_some() {
            let mut samples = Vec::new();
            for (offset, start, end) in moofs {
                if end - start > MAX_MOOF || track.table.len() >= MAX_FRAGMENT_SAMPLES {
                    break;
                }
                read_range(source.as_mut(), start, end, &mut bytes)?;
                append_fragment(&mut track, &bytes, offset, file_len, &mut samples)?;
            }
        }

        Ok(Self::with_track(source, file_len, track))
    }

    /// Lecteur d'une piste décrite par un autre conteneur (CAF) : même table de paquets,
    /// même lecture par tranches.
    pub(crate) fn from_track(mut source: Box<dyn ReadSeek>, track: Mpeg4Track) -> io::Result<Self> {
        let file_len = source.seek(SeekFrom::End(0))?;
        Ok(Self::with_track(source, file_len, track))
    }

    fn with_track(source: Box<dyn ReadSeek>, file_len: u64, track: Mpeg4Track) -> Self {
        let cursor = track.table.cursor_at(0);
        Self {
            source,
            file_len,
            track,
            cursor,
            buffer: Vec::new(),
            buffer_offset: 0,
            source_position: u64::MAX,
        }
    }

    pub(crate) fn track(&self) -> &Mpeg4Track {
        &self.track
    }

    /// Nombre de paquets de la piste.
    #[cfg(test)]
    pub(crate) fn packet_count(&self) -> u32 {
        self.track.table.len()
    }

    /// Index du prochain paquet rendu.
    pub(crate) fn position(&self) -> u32 {
        self.cursor.index()
    }

    /// Place la lecture sur le paquet `index` (borné à la fin de piste).
    pub(crate) fn seek_to_packet(&mut self, index: u32) {
        self.cursor = self.track.table.cursor_at(index);
    }

    /// Paquet contenant l'instant `time` (unités de la piste), ou le nombre de paquets.
    pub(crate) fn packet_at_time(&self, time: u64) -> u32 {
        self.track.table.sample_at_time(time)
    }

    /// Début du paquet `index`, en unités de la piste.
    #[cfg(test)]
    pub(crate) fn packet_time(&self, index: u32) -> u64 {
        self.track.table.time_at(index)
    }

    /// Paquet suivant ; `None` en fin de piste ou si ses données dépassent la fin du fichier.
    pub(crate) fn next_packet(&mut self) -> io::Result<Option<Mpeg4Packet<'_>>> {
        let mut cursor = self.cursor;
        let Some(SampleInfo {
            index,
            offset,
            size,
            time,
            duration,
        }) = self.track.table.next(&mut cursor)
        else {
            return Ok(None);
        };
        let size = size as usize;
        let Some(end) = offset
            .checked_add(size as u64)
            .filter(|&end| end <= self.file_len)
        else {
            return Ok(None);
        };
        let buffered_end = self.buffer_offset + self.buffer.len() as u64;
        if offset < self.buffer_offset || end > buffered_end {
            if !self.fill(offset, size)? {
                return Ok(None);
            }
        }
        self.cursor = cursor;
        let start = (offset - self.buffer_offset) as usize;
        Ok(Some(Mpeg4Packet {
            index,
            time,
            duration,
            data: &self.buffer[start..start + size],
        }))
    }

    /// Charge une tranche commençant à `offset` et contenant au moins `size` octets.
    fn fill(&mut self, offset: u64, size: usize) -> io::Result<bool> {
        let wanted = (size.max(STREAM_CHUNK) as u64).min(self.file_len - offset) as usize;
        if self.source_position != offset {
            self.source.seek(SeekFrom::Start(offset))?;
        }
        self.buffer.resize(wanted, 0);
        self.buffer_offset = offset;
        let mut total = 0;
        while total < wanted {
            match self.source.read(&mut self.buffer[total..]) {
                Ok(0) => break,
                Ok(count) => total += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    self.buffer.clear();
                    self.source_position = u64::MAX;
                    return Err(error);
                }
            }
        }
        self.buffer.truncate(total);
        self.source_position = offset + total as u64;
        Ok(total >= size)
    }
}
