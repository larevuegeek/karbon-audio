//! Secteur audio SACD : un octet d'en-tête (nombre de paquets, nombre de trames qui
//! commencent dans le secteur, drapeau DST), la description de chaque paquet (début de
//! trame, type, longueur sur 11 bits), l'instant de chaque trame qui commence, puis le
//! contenu des paquets. Une trame de 1/75 s s'étend sur plusieurs paquets et secteurs.

use crate::decoder::invalid_data;
use std::io;

/// Paquet de données audio (les autres : données annexes, remplissage).
pub(crate) const DATA_TYPE_AUDIO: u8 = 2;
const MAX_PACKETS: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SacdPacket {
    pub frame_start: bool,
    pub data_type: u8,
    /// Position du contenu dans le secteur et longueur.
    pub offset: usize,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SacdSector {
    pub dst: bool,
    pub packet_count: usize,
    pub packets: [SacdPacket; MAX_PACKETS],
    pub frame_count: usize,
    /// Instant (en trames) des trames qui commencent dans le secteur, dans l'ordre.
    pub frame_times: [u64; MAX_PACKETS],
}

impl SacdSector {
    pub(crate) fn parse(sector: &[u8]) -> io::Result<Self> {
        let invalid = || invalid_data("Secteur audio SACD invalide");
        let header = *sector.first().ok_or_else(invalid)?;
        let mut parsed = SacdSector {
            dst: header & 1 != 0,
            packet_count: usize::from(header >> 5),
            frame_count: usize::from((header >> 2) & 7),
            ..Self::default()
        };
        let mut position = 1;
        for packet in &mut parsed.packets[..parsed.packet_count] {
            let bytes = sector.get(position..position + 2).ok_or_else(invalid)?;
            packet.frame_start = bytes[0] & 0x80 != 0;
            packet.data_type = (bytes[0] >> 3) & 7;
            packet.len = usize::from(bytes[0] & 7) << 8 | usize::from(bytes[1]);
            position += 2;
        }
        let info_len = if parsed.dst { 4 } else { 3 };
        for time in &mut parsed.frame_times[..parsed.frame_count] {
            let bytes = sector.get(position..position + 3).ok_or_else(invalid)?;
            *time = super::time_to_frames(bytes[0], bytes[1], bytes[2]);
            position += info_len;
        }
        for packet in &mut parsed.packets[..parsed.packet_count] {
            packet.offset = position;
            position += packet.len;
        }
        if position > sector.len() {
            return Err(invalid());
        }
        Ok(parsed)
    }

    pub(crate) fn packets(&self) -> &[SacdPacket] {
        &self.packets[..self.packet_count]
    }

    pub(crate) fn frame_times(&self) -> &[u64] {
        &self.frame_times[..self.frame_count]
    }
}
