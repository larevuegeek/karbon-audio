//! Extension XBR (ETSI TS 102 114, 6.3) : débit supplémentaire du sous-flux d'extension,
//! résidu quantifié ajouté aux échantillons de sous-bande du Core après leur décodage (il ne
//! participe pas à la prédiction ADPCM). Quantification sans perte (D.2.2), codes en blocs
//! ou entiers bruts, transitions du Core si le drapeau de l'XBR le demande.

use super::dts_core::{
    BLOCK_BITS, CoreDecoder, MAX_CHANNELS, SUBBANDS, band_offset, clip, dequantizer, split_block,
};
use super::dts_crc::CrcKind;
use super::dts_header::{BLOCKS_PER_SUBSUBFRAME, CoreHeader};
use super::dts_tables::{LOSSLESS_STEP, SCALE_FACTOR_6BIT, SCALE_FACTOR_7BIT};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

pub(super) const XBR_SYNC: u32 = 0x655E_315E;
const MAX_CHSETS: usize = 4;

impl CoreDecoder {
    /// Ajoute le résidu de la trame XBR `data` (composante du sous-flux d'extension).
    pub(super) fn decode_xbr(&mut self, data: &[u8], header: &CoreHeader) -> io::Result<()> {
        let mut reader = BitReader::new(data);
        if reader.read_bits(32)? != XBR_SYNC {
            return Err(invalid_data("Synchronisation XBR absente"));
        }
        let header_size = reader.read_bits(6)? as usize + 1;
        let chsets = reader.read_bits(2)? as usize + 1;
        let mut sizes = [0usize; MAX_CHSETS];
        for size in &mut sizes[..chsets] {
            *size = reader.read_bits(14)? as usize + 1;
        }
        let use_transitions = reader.read_bit()?;
        let mut channels = [0usize; MAX_CHSETS];
        let mut subbands = [0usize; MAX_CHSETS * 8];
        let mut total = 0;
        for count in &mut channels[..chsets] {
            *count = reader.read_bits(3)? as usize + 1;
            let bits = reader.read_bits(2)? + 5;
            for _ in 0..*count {
                let bands = reader.read_bits(bits)? as usize + 1;
                if bands > SUBBANDS {
                    return Err(invalid_data("Sous-bandes XBR invalides"));
                }
                subbands[total] = bands;
                total += 1;
            }
        }
        if reader.position() > header_size * 8 {
            return Err(invalid_data("En-tête XBR tronqué"));
        }
        if !self
            .crc
            .accept_range(CrcKind::XbrHeader, data, 32, header_size * 8)
        {
            return Err(invalid_data("CRC de l'en-tête XBR invalide"));
        }
        let mut position = header_size * 8;
        let mut base = 0;
        for chset in 0..chsets {
            let end = base + channels[chset];
            if end <= self.channels() {
                let mut reader = super::dts_exss::reader_at(data, position)?;
                let mut offset = 0;
                for subframe in 0..self.subframes {
                    offset = self.decode_xbr_subframe(
                        &mut reader,
                        header,
                        base,
                        end,
                        &subbands,
                        use_transitions,
                        subframe,
                        offset,
                    )?;
                }
                for channel in base..end {
                    self.synth_bands[channel] = self.synth_bands[channel].max(subbands[channel]);
                }
                if reader.position() > sizes[chset] * 8 {
                    return Err(invalid_data("Ensemble XBR tronqué"));
                }
            }
            base = end;
            position += sizes[chset] * 8;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_xbr_subframe(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        first: usize,
        end: usize,
        subbands: &[usize],
        use_transitions: bool,
        subframe: usize,
        offset: usize,
    ) -> io::Result<usize> {
        let subsubframes = self.subsubframes[subframe];
        if offset + subsubframes * BLOCKS_PER_SUBSUBFRAME > header.blocks {
            return Err(invalid_data("Sous-trames XBR trop longues"));
        }
        let mut abits_bits = [0u32; MAX_CHANNELS];
        for bits in &mut abits_bits[first..end] {
            *bits = reader.read_bits(2)? + 2;
        }
        let mut abits = [[0u8; SUBBANDS]; MAX_CHANNELS];
        for channel in first..end {
            for band in 0..subbands[channel] {
                let value = reader.read_bits(abits_bits[channel])?;
                if value > 26 {
                    return Err(invalid_data("Allocation XBR invalide"));
                }
                abits[channel][band] = value as u8;
            }
        }
        let mut scale_bits = [0u32; MAX_CHANNELS];
        for bits in &mut scale_bits[first..end] {
            *bits = reader.read_bits(3)?;
            if *bits == 0 {
                return Err(invalid_data("Facteurs d'échelle XBR invalides"));
            }
        }
        let mut scales = [[[0i32; 2]; SUBBANDS]; MAX_CHANNELS];
        for channel in first..end {
            let table: &[u32] = if self.coding[channel].scale_book > 5 {
                &SCALE_FACTOR_7BIT
            } else {
                &SCALE_FACTOR_6BIT
            };
            let limit = if self.coding[channel].scale_book > 5 {
                128
            } else {
                64
            };
            let read = |reader: &mut BitReader| -> io::Result<i32> {
                let index = reader.read_bits(scale_bits[channel])? as usize;
                if index >= limit {
                    return Err(invalid_data("Facteur d'échelle XBR invalide"));
                }
                // Index réservés de la table : facteur nul.
                Ok(table.get(index).map_or(0, |&value| value as i32))
            };
            for band in 0..subbands[channel] {
                if abits[channel][band] > 0 {
                    scales[channel][band][0] = read(reader)?;
                    if use_transitions && self.transitions[subframe][channel][band] > 0 {
                        scales[channel][band][1] = read(reader)?;
                    }
                }
            }
        }
        for subsubframe in 0..subsubframes {
            let position = offset + subsubframe * BLOCKS_PER_SUBSUBFRAME;
            for channel in first..end {
                for band in 0..subbands[channel] {
                    let bits = usize::from(abits[channel][band]);
                    if bits == 0 {
                        continue;
                    }
                    let mut values = [0i32; BLOCKS_PER_SUBSUBFRAME];
                    if bits > 7 {
                        for value in &mut values {
                            *value = reader.read_signed(bits as u32 - 3)?;
                        }
                    } else {
                        for half in values.chunks_exact_mut(4) {
                            let code = reader.read_bits(BLOCK_BITS[bits - 1])?;
                            let valid = match bits {
                                1 => split_block::<3>(code, half),
                                2 => split_block::<5>(code, half),
                                3 => split_block::<7>(code, half),
                                4 => split_block::<9>(code, half),
                                5 => split_block::<13>(code, half),
                                6 => split_block::<17>(code, half),
                                _ => split_block::<25>(code, half),
                            };
                            if !valid {
                                return Err(invalid_data("Code en bloc XBR invalide"));
                            }
                        }
                    }
                    let transition = if use_transitions {
                        usize::from(self.transitions[subframe][channel][band])
                    } else {
                        0
                    };
                    let scale = if transition == 0 || subsubframe < transition {
                        scales[channel][band][0]
                    } else {
                        scales[channel][band][1]
                    };
                    let (factor, shift) = dequantizer(LOSSLESS_STEP[bits], scale);
                    let start = band_offset(channel, band) + position;
                    for (sample, &value) in self.subbands[start..start + BLOCKS_PER_SUBSUBFRAME]
                        .iter_mut()
                        .zip(&values)
                    {
                        let residual = clip(super::dts_core::round_shift(
                            i64::from(value) * factor,
                            shift,
                        ));
                        *sample = sample.wrapping_add(residual);
                    }
                }
            }
            if (subsubframe == subsubframes - 1 || header.dsync_per_subsubframe)
                && reader.read_bits(16)? != 0xFFFF
            {
                return Err(invalid_data("Mot DSYNC XBR invalide"));
            }
        }
        Ok(offset + subsubframes * BLOCKS_PER_SUBSUBFRAME)
    }
}
