//! Localisation des données d'un DSF (Sony) : chunks `DSD `, `fmt ` et `data`, little-endian.

use crate::source::codec::dsd::{DsdInterleave, DsdLayout};
use std::io::{self, Read, Seek, SeekFrom};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_dsf_layout(source: &mut (impl Read + Seek)) -> io::Result<DsdLayout> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 92];
    source.read_exact(&mut head)?;
    let u32_at = |offset: usize| u32::from_le_bytes(head[offset..offset + 4].try_into().unwrap());
    let u64_at = |offset: usize| u64::from_le_bytes(head[offset..offset + 8].try_into().unwrap());
    if &head[..4] != b"DSD " || u64_at(4) != 28 || &head[28..32] != b"fmt " {
        return Err(invalid("En-tête DSF absent"));
    }
    let format_size = u64_at(32);
    if format_size < 52 || u32_at(40) != 1 || u32_at(44) != 0 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "Version DSF non prise en charge"));
    }
    let channels = u32_at(52);
    let sample_rate = u32_at(56);
    let bits_per_sample = u32_at(60);
    let total_bits = u64_at(64);
    let block_size = u32_at(72);
    if !(1..=6).contains(&channels) || sample_rate == 0 || !matches!(bits_per_sample, 1 | 8) || block_size == 0 {
        return Err(invalid("Paramètres DSF incohérents"));
    }

    let data_chunk = 28 + format_size;
    source.seek(SeekFrom::Start(data_chunk))?;
    let mut data_header = [0u8; 12];
    source.read_exact(&mut data_header)?;
    if &data_header[..4] != b"data" {
        return Err(invalid("Chunk data DSF absent"));
    }
    let declared = u64::from_le_bytes(data_header[4..12].try_into().unwrap()).saturating_sub(12);
    let data_offset = data_chunk + 12;
    let group = u64::from(block_size) * u64::from(channels);
    let available = declared.min(file_len.saturating_sub(data_offset));
    let data_len = available - available % group;
    // Le dernier bloc est complété par des zéros : le nombre d'échantillons fait foi,
    // borné par les données réellement présentes.
    let total_bits = total_bits.min(data_len / u64::from(channels) * 8);
    Ok(DsdLayout {
        sample_rate,
        channels: channels as u16,
        interleave: DsdInterleave::Blocks {
            block_size,
            // « 1 bit par échantillon » signifie premier échantillon dans le bit de poids faible.
            lsb_first: bits_per_sample == 1,
        },
        data_offset,
        data_len,
        total_bits,
    })
}
