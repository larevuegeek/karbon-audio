//! Tags d'un flux progressif (morceau servi par un serveur, encore en téléchargement) :
//! lus sur ses premiers octets seulement (FLAC, ID3v2, Ogg, MP4 « faststart »), sans
//! attendre la fin. Ces octets sont ensuite rejoués depuis la mémoire au décodeur : la
//! source n'a pas à revenir en arrière.

use crate::decoder::ReadSeek;
use crate::tags::{Tags, read_tags_from};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

/// Octets lus pour les tags : les commentaires et le ReplayGain sont en tête ; une grande
/// pochette placée avant eux les rend illisibles (le flux est alors joué sans tags).
pub(super) const HEAD_BYTES: u64 = 256 * 1024;

/// Tags de la tête du flux, et le flux à décoder, au début.
pub(super) fn read_head_tags(mut reader: Box<dyn ReadSeek>) -> io::Result<(Tags, Box<dyn ReadSeek>)> {
    let mut head = Vec::new();
    (&mut reader).take(HEAD_BYTES).read_to_end(&mut head)?;
    let tags = read_tags_from(Cursor::new(head.as_slice())).unwrap_or_default();
    let position = head.len() as u64;
    Ok((tags, Box::new(ReplayedHead { head, inner: reader, position: 0, inner_position: position })))
}

/// Flux dont la tête est servie depuis la mémoire.
struct ReplayedHead {
    head: Vec<u8>,
    inner: Box<dyn ReadSeek>,
    position: u64,
    /// Position réelle de la source (après la tête lue).
    inner_position: u64,
}

impl Read for ReplayedHead {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(rest) = usize::try_from(self.position).ok().and_then(|start| self.head.get(start..)).filter(|rest| !rest.is_empty()) {
            let count = rest.len().min(buffer.len());
            buffer[..count].copy_from_slice(&rest[..count]);
            self.position += count as u64;
            return Ok(count);
        }
        if self.inner_position != self.position {
            self.inner_position = self.inner.seek(SeekFrom::Start(self.position))?;
        }
        let count = self.inner.read(buffer)?;
        self.position += count as u64;
        self.inner_position = self.position;
        Ok(count)
    }
}

impl Seek for ReplayedHead {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(target) => target,
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Position négative"))?,
            // La fin n'est connue que de la source.
            SeekFrom::End(delta) => {
                self.inner_position = self.inner.seek(SeekFrom::End(delta))?;
                self.inner_position
            }
        };
        self.position = target;
        Ok(target)
    }
}

#[cfg(test)]
#[path = "stream_head_tests.rs"]
mod tests;
