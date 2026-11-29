//! En-tête de trame FLAC (RFC 9639, section 9.1).

use super::flac_crc::crc8;
use crate::decoder::invalid_data;
use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChannelAssignment {
    /// Canaux codés séparément ; la valeur est le nombre de canaux.
    Independent(u16),
    LeftSide,
    SideRight,
    MidSide,
}

impl ChannelAssignment {
    pub(crate) fn channels(self) -> u16 {
        match self {
            Self::Independent(count) => count,
            _ => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameHeader {
    pub variable_block_size: bool,
    pub block_size: u32,
    /// `None` : fréquence de STREAMINFO.
    pub sample_rate: Option<u32>,
    pub channels: ChannelAssignment,
    /// `None` : profondeur de STREAMINFO.
    pub bits_per_sample: Option<u8>,
    /// Numéro de trame (blocs fixes) ou du premier échantillon (blocs variables).
    pub number: u64,
    /// Longueur de l'en-tête, CRC-8 compris.
    pub length: usize,
}

/// Les 15 premiers bits d'une trame : 1111 1111 1111 100.
pub(crate) fn has_frame_sync(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] & 0xFE == 0xF8
}

fn truncated() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "En-tête de trame FLAC tronqué")
}

/// Analyse l'en-tête au début de `bytes` et vérifie son CRC-8.
pub(crate) fn parse_frame_header(bytes: &[u8]) -> io::Result<FrameHeader> {
    if bytes.len() < 4 {
        return Err(truncated());
    }
    if !has_frame_sync(bytes) {
        return Err(invalid_data("Synchronisation de trame FLAC absente"));
    }
    let variable_block_size = bytes[1] & 0x01 != 0;
    let block_code = bytes[2] >> 4;
    let rate_code = bytes[2] & 0x0F;
    let channel_code = bytes[3] >> 4;
    let bits_code = (bytes[3] >> 1) & 0x07;
    if bytes[3] & 0x01 != 0 {
        return Err(invalid_data("Bit réservé de trame FLAC non nul"));
    }

    // Numéro codé comme l'UTF-8 historique : jusqu'à 7 octets et 36 bits.
    let mut position = 4;
    let first = *bytes.get(position).ok_or_else(truncated)?;
    let ones = first.leading_ones();
    let (mut number, extra) = match ones {
        0 => (u64::from(first), 0),
        2..=7 => (u64::from(first & (0x7F >> ones)), ones as usize - 1),
        _ => return Err(invalid_data("Numéro de trame FLAC mal codé")),
    };
    if !variable_block_size && extra > 5 {
        return Err(invalid_data("Numéro de trame FLAC trop long"));
    }
    position += 1;
    for _ in 0..extra {
        let byte = *bytes.get(position).ok_or_else(truncated)?;
        if byte & 0xC0 != 0x80 {
            return Err(invalid_data("Numéro de trame FLAC mal codé"));
        }
        number = (number << 6) | u64::from(byte & 0x3F);
        position += 1;
    }

    let mut read_extra = |count: usize| -> io::Result<u32> {
        let field = bytes.get(position..position + count).ok_or_else(truncated)?;
        position += count;
        Ok(field.iter().fold(0, |value, &byte| (value << 8) | u32::from(byte)))
    };

    let block_size = match block_code {
        0 => return Err(invalid_data("Taille de bloc FLAC réservée")),
        1 => 192,
        2..=5 => 576 << (block_code - 2),
        6 => read_extra(1)? + 1,
        7 => read_extra(2)? + 1,
        _ => 256 << (block_code - 8),
    };
    let sample_rate = match rate_code {
        0 => None,
        1 => Some(88_200),
        2 => Some(176_400),
        3 => Some(192_000),
        4 => Some(8_000),
        5 => Some(16_000),
        6 => Some(22_050),
        7 => Some(24_000),
        8 => Some(32_000),
        9 => Some(44_100),
        10 => Some(48_000),
        11 => Some(96_000),
        12 => Some(read_extra(1)? * 1000),
        13 => Some(read_extra(2)?),
        14 => Some(read_extra(2)? * 10),
        _ => return Err(invalid_data("Fréquence de trame FLAC invalide")),
    };
    let channels = match channel_code {
        0..=7 => ChannelAssignment::Independent(u16::from(channel_code) + 1),
        8 => ChannelAssignment::LeftSide,
        9 => ChannelAssignment::SideRight,
        10 => ChannelAssignment::MidSide,
        _ => return Err(invalid_data("Affectation de canaux FLAC réservée")),
    };
    let bits_per_sample = match bits_code {
        0 => None,
        1 => Some(8),
        2 => Some(12),
        4 => Some(16),
        5 => Some(20),
        6 => Some(24),
        7 => Some(32),
        _ => return Err(invalid_data("Profondeur de trame FLAC réservée")),
    };

    let crc = *bytes.get(position).ok_or_else(truncated)?;
    if crc8(&bytes[..position]) != crc {
        return Err(invalid_data("CRC-8 d'en-tête FLAC incorrect"));
    }

    Ok(FrameHeader {
        variable_block_size,
        block_size,
        sample_rate,
        channels,
        bits_per_sample,
        number,
        length: position + 1,
    })
}
