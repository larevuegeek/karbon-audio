//! En-tête de trame Core (ETSI TS 102 114, 5.4.2).

use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use crate::source::codec::dts::DTS_SAMPLE_RATES;
use std::io;

pub(super) const CORE_SYNC: u32 = 0x7FFE_8001;
/// Blocs de 32 échantillons par sous-sous-trame (8 échantillons de sous-bande).
pub(super) const BLOCKS_PER_SUBSUBFRAME: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CoreHeader {
    pub crc_present: bool,
    /// Blocs de 32 échantillons (NBLKS + 1).
    pub blocks: usize,
    /// Octets de la trame normalisée, extensions comprises (FSIZE + 1).
    pub frame_size: usize,
    pub amode: u8,
    pub sample_rate: u32,
    /// RATE = 0x1F : pas de quantification sans perte.
    pub lossless: bool,
    pub dynamic_range: bool,
    pub timestamp: bool,
    pub aux_data: bool,
    pub ext_audio_id: u8,
    pub ext_audio: bool,
    /// ASPF : DSYNC après chaque sous-sous-trame.
    pub dsync_per_subsubframe: bool,
    /// LFF : 0 sans LFE, 1 interpolation × 128, 2 interpolation × 64.
    pub lfe: u8,
    /// HFLAG : l'historique ADPCM de la trame précédente est utilisable.
    pub predictor_history: bool,
    /// FILTS : banc de reconstruction parfaite.
    pub perfect_filter: bool,
    pub pcm_resolution: u8,
    pub sum_difference_front: bool,
    pub sum_difference_surround: bool,
}

impl CoreHeader {
    /// Lit l'en-tête de flux (mot de synchronisation compris) ; mêmes refus que le décodeur de
    /// référence : trame de terminaison raccourcie, blocs hors sous-sous-trames entières.
    pub(super) fn parse(reader: &mut BitReader) -> io::Result<Self> {
        if reader.read_bits(32)? != CORE_SYNC {
            return Err(invalid_data("Synchronisation DTS absente"));
        }
        let _normal = reader.read_bit()?;
        let deficit = reader.read_bits(5)?;
        let crc_present = reader.read_bit()?;
        let blocks = reader.read_bits(7)? as usize + 1;
        let frame_size = reader.read_bits(14)? as usize + 1;
        let amode = reader.read_bits(6)? as u8;
        let sample_rate = DTS_SAMPLE_RATES[reader.read_bits(4)? as usize];
        let rate = reader.read_bits(5)?;
        let reserved = reader.read_bit()?;
        let dynamic_range = reader.read_bit()?;
        let timestamp = reader.read_bit()?;
        let aux_data = reader.read_bit()?;
        let _hdcd = reader.read_bit()?;
        let ext_audio_id = reader.read_bits(3)? as u8;
        let ext_audio = reader.read_bit()?;
        let dsync_per_subsubframe = reader.read_bit()?;
        let lfe = reader.read_bits(2)? as u8;
        let predictor_history = reader.read_bit()?;
        if crc_present {
            reader.read_bits(16)?;
        }
        let perfect_filter = reader.read_bit()?;
        let _version = reader.read_bits(4)?;
        let _copy_history = reader.read_bits(2)?;
        let pcm_resolution = reader.read_bits(3)? as u8;
        let sum_difference_front = reader.read_bit()?;
        let sum_difference_surround = reader.read_bit()?;
        let _dialog_normalization = reader.read_bits(4)?;
        if deficit != 31 {
            return Err(unsupported("Trame DTS de terminaison raccourcie"));
        }
        if !blocks.is_multiple_of(BLOCKS_PER_SUBSUBFRAME) {
            return Err(unsupported("Nombre de blocs DTS non pris en charge"));
        }
        if frame_size < 96 || sample_rate == 0 || reserved || lfe == 3 {
            return Err(invalid_data("En-tête de trame DTS invalide"));
        }
        if amode >= 10 {
            return Err(unsupported("Disposition de canaux DTS non prise en charge"));
        }
        if matches!(pcm_resolution, 4 | 7) {
            return Err(invalid_data("Résolution source DTS invalide"));
        }
        Ok(Self {
            crc_present,
            blocks,
            frame_size,
            amode,
            sample_rate,
            lossless: rate == 0x1F,
            dynamic_range,
            timestamp,
            aux_data,
            ext_audio_id,
            ext_audio,
            dsync_per_subsubframe,
            lfe,
            predictor_history,
            perfect_filter,
            pcm_resolution,
            sum_difference_front,
            sum_difference_surround,
        })
    }

    pub(super) fn samples(&self) -> usize {
        self.blocks * 32
    }

    /// Canaux principaux codés dans le Core (tableau 5-4).
    pub(super) fn primary_channels(&self) -> usize {
        usize::from(PRIMARY_CHANNELS[usize::from(self.amode)])
    }
}

const PRIMARY_CHANNELS: [u8; 10] = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5];

#[cfg(test)]
#[path = "dts_header_tests.rs"]
mod tests;
