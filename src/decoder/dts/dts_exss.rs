//! Sous-flux d'extension DTS-HD (ETSI TS 102 114, 7.5) : en-tête et descripteur du premier
//! actif audio, qui situe ses composantes (Core d'extension, XBR, XXCh, X96, LBR, XLL) dans
//! le sous-flux. Comme le décodeur de référence, un seul actif et une seule présentation sont
//! pris en charge ; les champs statiques absents d'une trame gardent leur valeur précédente.

use super::dts_crc::{CrcCheck, CrcKind};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(super) const EXSS_SYNC: u32 = 0x6458_2025;

/// Composantes de l'actif (tableau 7-15).
pub(super) const EXSS_CORE: u16 = 0x010;
pub(super) const EXSS_XBR: u16 = 0x020;
pub(super) const EXSS_XXCH: u16 = 0x040;
pub(super) const EXSS_X96: u16 = 0x080;
pub(super) const EXSS_LBR: u16 = 0x100;
pub(super) const EXSS_XLL: u16 = 0x200;
const EXSS_RESERVED_1: u16 = 0x400;
const EXSS_RESERVED_2: u16 = 0x800;

/// Position d'une composante dans le sous-flux, en octets depuis sa synchronisation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Component {
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ExssAsset {
    pub extension_mask: u16,
    pub xbr: Component,
    pub xxch: Component,
    pub x96: Component,
    pub lbr: Component,
    pub xll: Component,
    /// bExSSXLLSyncPresent, délai initial (trames) et position de la synchronisation XLL.
    pub xll_sync_present: bool,
    pub xll_delay_frames: u32,
    pub xll_sync_offset: usize,
    pub hd_stream_id: u8,
    /// bOne2OneMapChannels2Speakers ; sinon type de représentation (Lt/Rt, Lh/Rh…).
    pub one_to_one: bool,
    pub representation_type: u8,
}

/// État persistant du lecteur de sous-flux.
#[derive(Debug, Clone, Default)]
pub(super) struct ExssParser {
    static_fields: bool,
    mix_metadata: bool,
    mix_configurations: usize,
    mix_channels: [usize; 4],
    one_to_one: bool,
    representation_type: u8,
    embedded_stereo: bool,
    embedded_six: bool,
    channels_total: usize,
    pub crc: CrcCheck,
}

/// Canaux d'un masque d'activité de haut-parleurs (tableau 7-10) : certains bits désignent
/// une paire.
pub(super) fn count_mask_channels(mask: u32) -> usize {
    (mask.count_ones() + (mask & 0xAE66).count_ones()) as usize
}

/// Lecteur placé au bit `position` de `data`.
pub(super) fn reader_at(data: &[u8], position: usize) -> io::Result<BitReader<'_>> {
    let bytes = data
        .get(position / 8..)
        .ok_or_else(|| invalid_data("Position DTS hors du paquet"))?;
    let mut reader = BitReader::new(bytes);
    reader.skip_bits(position % 8)?;
    Ok(reader)
}

impl ExssParser {
    /// Analyse le sous-flux en tête de `data` ; renvoie sa taille et le premier actif.
    pub(super) fn parse(&mut self, data: &[u8]) -> io::Result<(usize, ExssAsset)> {
        let mut reader = BitReader::new(data);
        if reader.read_bits(32)? != EXSS_SYNC {
            return Err(invalid_data("Synchronisation EXSS absente"));
        }
        reader.read_bits(8)?;
        let index = reader.read_bits(2)? as usize;
        let wide = reader.read_bit()?;
        let header_size = reader.read_bits(8 + 4 * u32::from(wide))? as usize + 1;
        let size_bits = 16 + 4 * u32::from(wide);
        let size = reader.read_bits(size_bits)? as usize + 1;
        if size > data.len() || header_size > size {
            return Err(invalid_data("Sous-flux EXSS tronqué"));
        }
        // CRC de nExtSSIndex (après les bits libres de l'utilisateur) à la fin de l'en-tête.
        if !self
            .crc
            .accept_range(CrcKind::ExssHeader, data, 40, header_size * 8)
        {
            return Err(invalid_data("CRC de l'en-tête EXSS invalide"));
        }
        self.static_fields = reader.read_bit()?;
        let assets = if self.static_fields {
            // Horloge de référence, durée de trame, horodatage.
            reader.read_bits(5)?;
            if reader.read_bit()? {
                reader.skip_bits(36)?;
            }
            let presentations = reader.read_bits(3)? as usize + 1;
            let assets = reader.read_bits(3)? as usize + 1;
            if presentations > 1 || assets > 1 {
                return Err(unsupported("Plusieurs présentations ou actifs DTS-HD"));
            }
            let active = reader.read_bits(index as u32 + 1)?;
            reader.skip_bits(active.count_ones() as usize * 8)?;
            self.mix_metadata = reader.read_bit()?;
            if self.mix_metadata {
                reader.read_bits(2)?;
                let mask_bits = (reader.read_bits(2)? + 1) << 2;
                self.mix_configurations = reader.read_bits(2)? as usize + 1;
                for configuration in 0..self.mix_configurations {
                    self.mix_channels[configuration] =
                        count_mask_channels(reader.read_bits(mask_bits)?);
                }
            }
            assets
        } else {
            1
        };
        let mut asset = ExssAsset::default();
        let mut offset = header_size;
        let asset_size = reader.read_bits(size_bits)? as usize + 1;
        if offset + asset_size > size {
            return Err(invalid_data("Actif EXSS hors du sous-flux"));
        }
        debug_assert_eq!(assets, 1);
        let (core_size, lbr_size) =
            self.parse_descriptor(&mut reader, data, size_bits, &mut asset)?;
        // Composantes rangées dans l'ordre des bits du masque.
        let mask = asset.extension_mask;
        let mut remaining = asset_size;
        let mut place = |bit: u16, size: usize| -> io::Result<Component> {
            if mask & bit == 0 {
                return Ok(Component::default());
            }
            if size > remaining {
                return Err(invalid_data("Composante EXSS hors de l'actif"));
            }
            let component = Component { offset, size };
            offset += size;
            remaining -= size;
            Ok(component)
        };
        place(EXSS_CORE, core_size)?;
        asset.xbr = place(EXSS_XBR, asset.xbr.size)?;
        asset.xxch = place(EXSS_XXCH, asset.xxch.size)?;
        asset.x96 = place(EXSS_X96, asset.x96.size)?;
        asset.lbr = place(EXSS_LBR, lbr_size)?;
        asset.xll = place(EXSS_XLL, asset.xll.size)?;
        Ok((size, asset))
    }

    fn parse_descriptor(
        &mut self,
        reader: &mut BitReader,
        data: &[u8],
        size_bits: u32,
        asset: &mut ExssAsset,
    ) -> io::Result<(usize, usize)> {
        let start = reader.position();
        let (mut core_size, mut lbr_size) = (0, 0);
        let descriptor_size = reader.read_bits(9)? as usize + 1;
        reader.read_bits(3)?;
        if self.static_fields {
            if reader.read_bit()? {
                reader.read_bits(4)?;
            }
            if reader.read_bit()? {
                reader.read_bits(24)?;
            }
            if reader.read_bit()? {
                let text = reader.read_bits(10)? as usize + 1;
                reader.skip_bits(text * 8)?;
            }
            // Résolution, fréquence maximale.
            reader.read_bits(9)?;
            self.channels_total = reader.read_bits(8)? as usize + 1;
            self.one_to_one = reader.read_bit()?;
            if self.one_to_one {
                self.embedded_stereo = self.channels_total > 2 && reader.read_bit()?;
                self.embedded_six = self.channels_total > 6 && reader.read_bit()?;
                let mut mask_bits = 0;
                if reader.read_bit()? {
                    mask_bits = (reader.read_bits(2)? + 1) << 2;
                    reader.read_bits(mask_bits)?;
                }
                let remap_sets = reader.read_bits(3)? as usize;
                if remap_sets > 0 && mask_bits == 0 {
                    return Err(invalid_data(
                        "Remappage DTS-HD sans masque de haut-parleurs",
                    ));
                }
                let mut speakers = [0usize; 8];
                for count in speakers.iter_mut().take(remap_sets) {
                    *count = count_mask_channels(reader.read_bits(mask_bits)?);
                }
                for &count in speakers.iter().take(remap_sets) {
                    let channels = reader.read_bits(5)? + 1;
                    for _ in 0..count {
                        let mask = reader.read_bits(channels)?;
                        reader.skip_bits(mask.count_ones() as usize * 5)?;
                    }
                }
            } else {
                self.embedded_stereo = false;
                self.embedded_six = false;
                self.representation_type = reader.read_bits(3)? as u8;
            }
        }
        asset.one_to_one = self.one_to_one;
        asset.representation_type = self.representation_type;
        // Dynamique, dialogue, métadonnées de mixage.
        let drc = reader.read_bit()?;
        if drc {
            reader.read_bits(8)?;
        }
        if reader.read_bit()? {
            reader.read_bits(5)?;
        }
        if drc && self.embedded_stereo {
            reader.read_bits(8)?;
        }
        if self.mix_metadata && reader.read_bit()? {
            reader.read_bits(7)?;
            if reader.read_bits(2)? == 3 {
                reader.read_bits(8)?;
            } else {
                reader.read_bits(3)?;
            }
            if reader.read_bit()? {
                for &channels in &self.mix_channels[..self.mix_configurations] {
                    reader.skip_bits(6 * channels)?;
                }
            } else {
                reader.skip_bits(6 * self.mix_configurations)?;
            }
            let mut channels = self.channels_total;
            if self.embedded_six {
                channels += 6;
            }
            if self.embedded_stereo {
                channels += 2;
            }
            for &outputs in &self.mix_channels[..self.mix_configurations] {
                if outputs == 0 {
                    return Err(invalid_data("Configuration de mixage DTS-HD vide"));
                }
                for _ in 0..channels {
                    let mask = reader.read_bits(outputs as u32)?;
                    reader.skip_bits(mask.count_ones() as usize * 6)?;
                }
            }
        }
        // Navigation : tailles des composantes.
        match reader.read_bits(2)? {
            0 => {
                asset.extension_mask = reader.read_bits(12)? as u16;
                let mask = asset.extension_mask;
                if mask & EXSS_CORE != 0 {
                    core_size = reader.read_bits(14)? as usize + 1;
                    if reader.read_bit()? {
                        reader.read_bits(2)?;
                    }
                }
                if mask & EXSS_XBR != 0 {
                    asset.xbr.size = reader.read_bits(14)? as usize + 1;
                }
                if mask & EXSS_XXCH != 0 {
                    asset.xxch.size = reader.read_bits(14)? as usize + 1;
                }
                if mask & EXSS_X96 != 0 {
                    asset.x96.size = reader.read_bits(12)? as usize + 1;
                }
                if mask & EXSS_LBR != 0 {
                    lbr_size = parse_lbr(reader)?;
                }
                if mask & EXSS_XLL != 0 {
                    parse_xll(reader, size_bits, asset)?;
                }
                if mask & EXSS_RESERVED_1 != 0 {
                    reader.read_bits(16)?;
                }
                if mask & EXSS_RESERVED_2 != 0 {
                    reader.read_bits(16)?;
                }
            }
            1 => {
                asset.extension_mask = EXSS_XLL;
                parse_xll(reader, size_bits, asset)?;
            }
            2 => {
                asset.extension_mask = EXSS_LBR;
                lbr_size = parse_lbr(reader)?;
            }
            _ => {
                asset.extension_mask = 0;
                reader.read_bits(22)?;
                if reader.read_bit()? {
                    reader.read_bits(3)?;
                }
            }
        }
        if asset.extension_mask & EXSS_XLL != 0 {
            asset.hd_stream_id = reader.read_bits(3)? as u8;
        }
        let end = start + descriptor_size * 8;
        if reader.position() > end || end > data.len() * 8 {
            return Err(invalid_data("Descripteur d'actif DTS-HD tronqué"));
        }
        Ok((core_size, lbr_size))
    }
}

fn parse_lbr(reader: &mut BitReader) -> io::Result<usize> {
    let size = reader.read_bits(14)? as usize + 1;
    if reader.read_bit()? {
        reader.read_bits(2)?;
    }
    Ok(size)
}

fn parse_xll(reader: &mut BitReader, size_bits: u32, asset: &mut ExssAsset) -> io::Result<()> {
    asset.xll.size = reader.read_bits(size_bits)? as usize + 1;
    asset.xll_sync_present = reader.read_bit()?;
    if asset.xll_sync_present {
        reader.read_bits(4)?;
        let delay_bits = reader.read_bits(5)? + 1;
        asset.xll_delay_frames = reader.read_bits_u64(delay_bits)? as u32;
        asset.xll_sync_offset = reader.read_bits(size_bits)? as usize;
    } else {
        asset.xll_delay_frames = 0;
        asset.xll_sync_offset = 0;
    }
    Ok(())
}

#[cfg(test)]
#[path = "dts_exss_tests.rs"]
mod tests;
