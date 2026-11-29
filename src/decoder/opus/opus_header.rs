//! Description d'un flux Opus : en-tête `OpusHead` d'Ogg (RFC 7845, section 5.1) ou boîte
//! `dOps` de MPEG-4 (encapsulation Opus dans ISOBMFF, section 4.3.2), table de répartition
//! des canaux entre flux élémentaires.

use crate::decoder::{invalid_data, unsupported};
use std::io;

/// Ordre Vorbis (RFC 7845, section 5.1.1.2) → ordre WAVE : `ORDER[c - 1][k]` est le canal
/// Vorbis rendu en position WAVE `k`.
const VORBIS_TO_WAVE: [&[usize]; 8] = [
    &[0],
    &[0, 1],
    &[0, 2, 1],
    &[0, 1, 2, 3],
    &[0, 2, 1, 3, 4],
    &[0, 2, 1, 5, 3, 4],
    &[0, 2, 1, 6, 5, 3, 4],
    &[0, 2, 1, 7, 5, 6, 3, 4],
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpusHeader {
    pub channels: usize,
    pub pre_skip: u16,
    pub input_rate: u32,
    /// Gain de sortie en dB, format Q7.8.
    pub output_gain: i16,
    pub family: u8,
    pub streams: usize,
    pub coupled: usize,
    /// Pour chaque canal décodé : indice de canal codé, 255 = silence.
    pub mapping: Vec<u8>,
}

impl OpusHeader {
    /// Paquet d'identification Ogg (`OpusHead`, petit-boutiste).
    pub(crate) fn parse_ogg(packet: &[u8]) -> io::Result<Self> {
        if packet.len() < 19 || !packet.starts_with(b"OpusHead") {
            return Err(invalid_data("En-tête OpusHead tronqué"));
        }
        if packet[8] & 0xF0 != 0 {
            return Err(unsupported("Version d'en-tête Opus non prise en charge"));
        }
        Self::build(
            packet[9],
            u16::from_le_bytes([packet[10], packet[11]]),
            u32::from_le_bytes([packet[12], packet[13], packet[14], packet[15]]),
            i16::from_le_bytes([packet[16], packet[17]]),
            packet[18],
            &packet[19..],
        )
    }

    /// Contenu de la boîte MPEG-4 `dOps` (gros-boutiste).
    pub(crate) fn parse_dops(payload: &[u8]) -> io::Result<Self> {
        if payload.len() < 11 {
            return Err(invalid_data("Boîte dOps tronquée"));
        }
        if payload[0] != 0 {
            return Err(unsupported("Version de boîte dOps non prise en charge"));
        }
        Self::build(
            payload[1],
            u16::from_be_bytes([payload[2], payload[3]]),
            u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]),
            i16::from_be_bytes([payload[8], payload[9]]),
            payload[10],
            &payload[11..],
        )
    }

    fn build(
        channels: u8,
        pre_skip: u16,
        input_rate: u32,
        output_gain: i16,
        family: u8,
        table: &[u8],
    ) -> io::Result<Self> {
        let channels = usize::from(channels);
        if channels == 0 {
            return Err(invalid_data("Flux Opus sans canal"));
        }
        let (streams, coupled, mapping) = if family == 0 {
            if channels > 2 {
                return Err(invalid_data("Famille Opus 0 limitée à deux canaux"));
            }
            (1, channels - 1, (0..channels as u8).collect())
        } else {
            if table.len() < 2 + channels {
                return Err(invalid_data("Table de canaux Opus tronquée"));
            }
            let streams = usize::from(table[0]);
            let coupled = usize::from(table[1]);
            if streams == 0 || coupled > streams || streams + coupled > 255 {
                return Err(invalid_data("Nombre de flux Opus incohérent"));
            }
            let mapping = table[2..2 + channels].to_vec();
            if mapping.iter().any(|&index| index != 255 && usize::from(index) >= streams + coupled) {
                return Err(invalid_data("Table de canaux Opus invalide"));
            }
            if family == 1 && channels > 8 {
                return Err(invalid_data("Famille Opus 1 limitée à huit canaux"));
            }
            (streams, coupled, mapping)
        };
        Ok(Self { channels, pre_skip, input_rate, output_gain, family, streams, coupled, mapping })
    }

    /// Canal décodé placé en position `k` de la sortie (ordre WAVE pour la famille 1).
    pub(crate) fn output_order(&self) -> Vec<usize> {
        if self.family == 1 && self.channels <= 8 {
            VORBIS_TO_WAVE[self.channels - 1].to_vec()
        } else {
            (0..self.channels).collect()
        }
    }
}

#[cfg(test)]
#[path = "opus_header_tests.rs"]
mod tests;
