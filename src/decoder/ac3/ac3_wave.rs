//! Localisation du chunk `data` d'un RIFF/WAVE portant de l'AC-3 (format 0x2000 ou rafales
//! SPDIF dans du PCM) : le flux AC-3 occupe ce chunk, les autres sont ignorés.

use crate::decoder::invalid_data;
use std::io::{self, Read, Seek, SeekFrom};

const MAX_CHUNKS: usize = 4096;

/// Bornes `[début, fin)` du chunk `data`, ramenées à la taille physique du fichier.
pub(super) fn find_wave_data(source: &mut (impl Read + Seek)) -> io::Result<(u64, u64)> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; 12];
    source.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err(invalid_data("En-tête RIFF/WAVE absent"));
    }
    let mut position = 12u64;
    for _ in 0..MAX_CHUNKS {
        if position + 8 > file_len {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        let mut chunk = [0u8; 8];
        source.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let content = position + 8;
        if &chunk[..4] == b"data" {
            // Taille nulle ou maximale : enregistrement continu, jusqu'à la fin du fichier.
            let end = if length == 0 || length == u64::from(u32::MAX) {
                file_len
            } else {
                content.saturating_add(length).min(file_len)
            };
            return Ok((content, end));
        }
        position = content.saturating_add(length).saturating_add(length & 1);
    }
    Err(invalid_data("Chunk data WAVE absent"))
}
