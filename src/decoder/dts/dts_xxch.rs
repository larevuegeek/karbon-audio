//! Extension XXCh (ETSI TS 102 114, 6.5) : canaux au-delà du 5.1, dans le Core ou dans le
//! sous-flux d'extension. Un seul ensemble de canaux, comme le décodeur de référence ; les
//! canaux suivent la syntaxe du Core (sans LFE ni nombre de sous-sous-trames).
//!
//! Le mixage incorporé par l'encodeur (canaux XXCh ajoutés aux canaux du Core, sortie du
//! Core mise à l'échelle) est décrit ici et retiré après la synthèse (`dts_frame`).

use super::dts_core::{CoreDecoder, MAX_CHANNELS};
use super::dts_crc::{CrcKind, crc16};
use super::dts_exss::reader_at;
use super::dts_header::CoreHeader;
use super::dts_speakers::{SPEAKER_CS, SPEAKER_LS, SPEAKER_LSS, SPEAKER_RS, SPEAKER_RSS};
use super::dts_xll_tables::{DMIX_TABLE, INV_DMIX_TABLE};
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(super) const XXCH_SYNC: u32 = 0x4700_4A03;

/// Description de l'ensemble XXCh décodé.
#[derive(Debug, Clone, Copy)]
pub(super) struct XxchInfo {
    /// Bits utiles des masques de haut-parleurs.
    pub mask_bits: u32,
    /// Haut-parleurs du Core (Ls/Rs pouvant devenir Lss/Rss) et de l'ensemble.
    pub core_mask: u32,
    pub speaker_mask: u32,
    pub channels: usize,
    /// Mixage incorporé : inverse de l'échelle du Core (Q16), cibles et coefficients (Q15)
    /// de chaque canal de l'ensemble, dans l'ordre des bits des cibles.
    pub downmix_embedded: bool,
    pub scale_inverse: i32,
    pub targets: [u32; MAX_CHANNELS],
    pub coefficients: [[i32; 32]; MAX_CHANNELS],
}

/// Cherche l'XXCh d'une trame Core, en mots de 32 bits depuis la fin (une fausse
/// synchronisation est possible plus tôt) : la taille d'en-tête doit tenir dans le paquet
/// et son CRC être valide. `packet` contient la trame Core et la suite du paquet.
pub(super) fn find_core_xxch(packet: &[u8], frame_size: usize, first_word: usize) -> Option<usize> {
    let word = |position: usize| {
        packet
            .get(position * 4..position * 4 + 4)
            .map_or(0, |bytes| {
                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            })
    };
    let last = (frame_size / 4).min(packet.len() / 4).checked_sub(1)?;
    let mut next = 0;
    for position in (first_word..=last).rev() {
        let current = word(position);
        if current == XXCH_SYNC {
            let size = (next >> 26) as usize + 1;
            let distance = packet.len() - position * 4;
            if size >= 11
                && size <= distance
                && crc16(&packet[(position + 1) * 4..position * 4 + size]) == 0
            {
                return Some(position * 32);
            }
        }
        next = current;
    }
    None
}

impl CoreDecoder {
    /// Décode la trame XXCh qui commence au bit `start` de `data` ; `core_mask` est le
    /// masque des haut-parleurs du Core (canaux principaux et LFE). Le CRC de l'en-tête est
    /// vérifié pour une trame du sous-flux (`exss`) ; dans la trame Core, sa validité a servi à
    /// la trouver (`find_core_xxch`).
    pub(super) fn decode_xxch(
        &mut self,
        data: &[u8],
        start: usize,
        header: &CoreHeader,
        core_mask: u32,
        exss: bool,
    ) -> io::Result<XxchInfo> {
        let mut reader = reader_at(data, start)?;
        if reader.read_bits(32)? != XXCH_SYNC {
            return Err(invalid_data("Synchronisation XXCh absente"));
        }
        let header_size = reader.read_bits(6)? as usize + 1;
        if exss
            && !self.crc.accept_range(
                CrcKind::XxchHeader,
                data,
                start + 32,
                start + header_size * 8,
            )
        {
            return Err(invalid_data("CRC de l'en-tête XXCh invalide"));
        }
        let chset_crc = reader.read_bit()?;
        let mask_bits = reader.read_bits(5)? + 1;
        if mask_bits as usize <= SPEAKER_CS {
            return Err(invalid_data("Masque XXCh trop court"));
        }
        if reader.read_bits(2)? > 0 {
            return Err(unsupported("Plusieurs ensembles XXCh"));
        }
        let chset_size = reader.read_bits(14)? as usize + 1;
        let declared_core = reader.read_bits(mask_bits)?;
        // Ls/Rs du Core peuvent être annoncés en Lss/Rss.
        let mut mask = core_mask;
        if mask & (1 << SPEAKER_LS) != 0 && declared_core & (1 << SPEAKER_LSS) != 0 {
            mask = (mask & !(1 << SPEAKER_LS)) | (1 << SPEAKER_LSS);
        }
        if mask & (1 << SPEAKER_RS) != 0 && declared_core & (1 << SPEAKER_RSS) != 0 {
            mask = (mask & !(1 << SPEAKER_RS)) | (1 << SPEAKER_RSS);
        }
        if mask != declared_core {
            return Err(invalid_data("Masque du Core XXCh incohérent"));
        }
        if reader.position() > header_size * 8 {
            return Err(invalid_data("En-tête XXCh tronqué"));
        }
        let chset_start = start + header_size * 8;
        let mut reader = reader_at(data, chset_start)?;
        let chset_header_size = reader.read_bits(7)? as usize + 1;
        // CRC facultatif de l'en-tête d'ensemble, de sa taille à son CRC.
        if chset_crc
            && !self.crc.accept_range(
                CrcKind::XxchChannelSet,
                data,
                chset_start,
                chset_start + chset_header_size * 8,
            )
        {
            return Err(invalid_data("CRC d'en-tête d'ensemble XXCh invalide"));
        }
        let channels = reader.read_bits(3)? as usize + 1;
        if self.channels() + channels > MAX_CHANNELS {
            return Err(unsupported("Trop de canaux XXCh"));
        }
        let speaker_mask = reader.read_bits(mask_bits - SPEAKER_CS as u32)? << SPEAKER_CS;
        if speaker_mask.count_ones() as usize != channels {
            return Err(invalid_data("Masque XXCh invalide"));
        }
        if speaker_mask & declared_core != 0 {
            return Err(invalid_data("Masque XXCh recouvrant le Core"));
        }
        let mut info = XxchInfo {
            mask_bits,
            core_mask: declared_core,
            speaker_mask,
            channels,
            downmix_embedded: false,
            scale_inverse: 0,
            targets: [0; MAX_CHANNELS],
            coefficients: [[0; 32]; MAX_CHANNELS],
        };
        if reader.read_bit()? {
            info.downmix_embedded = reader.read_bit()?;
            // Échelle : DmixTable[4·code − 4] (−40 dB et au-delà).
            let index = (reader.read_bits(6)? as usize * 4).wrapping_sub(44);
            info.scale_inverse = *INV_DMIX_TABLE
                .get(index)
                .ok_or_else(|| invalid_data("Échelle de mixage XXCh invalide"))?;
            for target in &mut info.targets[..channels] {
                *target = reader.read_bits(mask_bits)?;
                if *target & declared_core != *target {
                    return Err(invalid_data("Mixage XXCh vers un canal absent"));
                }
            }
            for channel in 0..channels {
                let mut count = 0;
                for speaker in 0..mask_bits {
                    if info.targets[channel] & (1 << speaker) == 0 {
                        continue;
                    }
                    let code = reader.read_bits(7)?;
                    let level = (code & 63) as usize;
                    let coefficient = if level > 0 {
                        *DMIX_TABLE
                            .get(level * 4 - 4)
                            .ok_or_else(|| invalid_data("Coefficient de mixage XXCh invalide"))?
                    } else {
                        0
                    };
                    info.coefficients[channel][count] = if code & 64 == 0 {
                        -coefficient
                    } else {
                        coefficient
                    };
                    count += 1;
                }
            }
        }
        // `reader` compte depuis l'en-tête d'ensemble : la fin de celui-ci est relative.
        self.decode_xxch_channels(&mut reader, header, channels, chset_header_size * 8)?;
        if reader.position() > chset_size * 8 {
            return Err(invalid_data("Ensemble XXCh tronqué"));
        }
        Ok(info)
    }
}

#[cfg(test)]
#[path = "dts_xxch_tests.rs"]
mod tests;
