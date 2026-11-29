//! En-tête d'une trame DST (ISO/IEC 14496-3, sous-partie 10) : mode (DST ou DSD en clair),
//! segmentation des canaux, affectation des filtres et tables de probabilité aux segments,
//! demi-probabilité, puis filtres et tables. Une structure réutilisée de trame en trame.

use super::dst_tables::{DST_FILTER_CODING, DST_PTABLE_CODING, read_dst_table};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

pub(crate) const DST_MAX_CHANNELS: usize = 6;
/// Segments par canal (norme : 4 pour les filtres, 8 pour les tables de probabilité).
pub(crate) const DST_MAX_FILTER_SEGMENTS: usize = 4;
pub(crate) const DST_MAX_PTABLE_SEGMENTS: usize = 8;
/// Longueur minimale d'un segment, en échantillons.
pub(crate) const DST_MIN_FILTER_SEGMENT: usize = 1024;
pub(crate) const DST_MIN_PTABLE_SEGMENT: usize = 32;
pub(crate) const DST_MAX_FILTER_LENGTH: usize = DST_FILTER_CODING.max_length();
pub(crate) const DST_MAX_PTABLE_LENGTH: usize = DST_PTABLE_CODING.max_length();

/// Découpage des canaux en segments et table (filtre ou probabilités) de chaque segment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DstSegmentation {
    pub counts: [usize; DST_MAX_CHANNELS],
    /// Octet de début de chaque segment (les segments sont des multiples de 8 échantillons).
    pub starts: [[usize; DST_MAX_PTABLE_SEGMENTS]; DST_MAX_CHANNELS],
    pub tables: [[usize; DST_MAX_PTABLE_SEGMENTS]; DST_MAX_CHANNELS],
    /// Nombre de tables distinctes.
    pub table_count: usize,
}

pub(crate) enum DstFrameKind {
    /// DSD non compressé : octets entrelacés par canal à partir du deuxième octet.
    Plain,
    /// Données arithmétiques à partir de ce bit.
    Coded { arithmetic_bit: usize },
}

pub(crate) struct DstFrameHeader {
    pub filters: DstSegmentation,
    pub ptables: DstSegmentation,
    pub half_probability: [bool; DST_MAX_CHANNELS],
    pub filter_lengths: Vec<usize>,
    /// `DST_MAX_FILTER_LENGTH` coefficients par filtre.
    pub filter_coefficients: Vec<i32>,
    pub ptable_lengths: Vec<usize>,
    /// `DST_MAX_PTABLE_LENGTH` entrées par table.
    pub ptable_values: Vec<i32>,
}

/// Bits nécessaires pour écrire `value` (0 pour 0).
pub(crate) fn dst_bit_width(value: usize) -> u32 {
    usize::BITS - value.leading_zeros()
}

fn read_segmentation(
    reader: &mut BitReader,
    channels: usize,
    frame_bytes: usize,
    max_segments: usize,
    min_segment: usize,
    segmentation: &mut DstSegmentation,
) -> io::Result<()> {
    let shared = reader.read_bit()?;
    let largest = frame_bytes - min_segment / 8;
    let mut resolution = 0;
    for channel in 0..if shared { 1 } else { channels } {
        let mut start = 0;
        let mut available = largest;
        let mut count = 1;
        segmentation.starts[channel][0] = 0;
        while !reader.read_bit()? {
            if count == max_segments {
                return Err(invalid_data("Trop de segments DST"));
            }
            // Résolution (en octets) lue une fois pour toute la trame.
            if resolution == 0 {
                resolution = reader.read_bits(dst_bit_width(largest))? as usize;
                if resolution == 0 || resolution > largest {
                    return Err(invalid_data("Résolution de segmentation DST invalide"));
                }
            }
            let length = reader.read_bits(dst_bit_width(available / resolution))? as usize * resolution;
            if length * 8 < min_segment || start + length + min_segment / 8 > frame_bytes {
                return Err(invalid_data("Segment DST invalide"));
            }
            start += length;
            available = available.saturating_sub(length);
            segmentation.starts[channel][count] = start;
            count += 1;
        }
        segmentation.counts[channel] = count;
    }
    if shared {
        for channel in 1..channels {
            segmentation.counts[channel] = segmentation.counts[0];
            segmentation.starts[channel] = segmentation.starts[0];
        }
    }
    Ok(())
}

fn read_mapping(
    reader: &mut BitReader,
    channels: usize,
    max_tables: usize,
    segmentation: &mut DstSegmentation,
) -> io::Result<()> {
    let shared = reader.read_bit()?;
    if shared && segmentation.counts[1..channels].iter().any(|&count| count != segmentation.counts[0]) {
        return Err(invalid_data("Affectation DST commune à des segmentations différentes"));
    }
    let mut count = 1;
    segmentation.tables[0][0] = 0;
    for channel in 0..if shared { 1 } else { channels } {
        for segment in 0..segmentation.counts[channel] {
            if channel == 0 && segment == 0 {
                continue;
            }
            let table = reader.read_bits(dst_bit_width(count))? as usize;
            if table == count {
                count += 1;
                if count > max_tables {
                    return Err(invalid_data("Trop de tables DST"));
                }
            } else if table > count {
                return Err(invalid_data("Numéro de table DST invalide"));
            }
            segmentation.tables[channel][segment] = table;
        }
    }
    if shared {
        for channel in 1..channels {
            segmentation.tables[channel] = segmentation.tables[0];
        }
    }
    segmentation.table_count = count;
    Ok(())
}

impl DstFrameHeader {
    pub(crate) fn new(channels: usize) -> Self {
        let filters = channels * DST_MAX_FILTER_SEGMENTS;
        let ptables = channels * DST_MAX_PTABLE_SEGMENTS;
        Self {
            filters: DstSegmentation::default(),
            ptables: DstSegmentation::default(),
            half_probability: [false; DST_MAX_CHANNELS],
            filter_lengths: vec![0; filters],
            filter_coefficients: vec![0; filters * DST_MAX_FILTER_LENGTH],
            ptable_lengths: vec![0; ptables],
            ptable_values: vec![0; ptables * DST_MAX_PTABLE_LENGTH],
        }
    }

    /// Lit l'en-tête ; `channels` de 1 à `DST_MAX_CHANNELS`, `frame_bytes` octets par canal.
    pub(crate) fn read(&mut self, frame: &[u8], channels: usize, frame_bytes: usize) -> io::Result<DstFrameKind> {
        let mut reader = BitReader::new(frame);
        if !reader.read_bit()? {
            return Ok(DstFrameKind::Plain);
        }
        let same_segmentation = reader.read_bit()?;
        read_segmentation(
            &mut reader,
            channels,
            frame_bytes,
            DST_MAX_FILTER_SEGMENTS,
            DST_MIN_FILTER_SEGMENT,
            &mut self.filters,
        )?;
        if same_segmentation {
            self.ptables = self.filters;
        } else {
            read_segmentation(
                &mut reader,
                channels,
                frame_bytes,
                DST_MAX_PTABLE_SEGMENTS,
                DST_MIN_PTABLE_SEGMENT,
                &mut self.ptables,
            )?;
        }
        let same_mapping = reader.read_bit()?;
        read_mapping(&mut reader, channels, self.filter_lengths.len(), &mut self.filters)?;
        if same_mapping {
            if self.ptables.counts != self.filters.counts {
                return Err(invalid_data("Affectation DST commune à des segmentations différentes"));
            }
            self.ptables.tables = self.filters.tables;
            self.ptables.table_count = self.filters.table_count;
        } else {
            read_mapping(&mut reader, channels, self.ptable_lengths.len(), &mut self.ptables)?;
        }
        for half in &mut self.half_probability[..channels] {
            *half = reader.read_bit()?;
        }
        for filter in 0..self.filters.table_count {
            let values = &mut self.filter_coefficients[filter * DST_MAX_FILTER_LENGTH..][..DST_MAX_FILTER_LENGTH];
            self.filter_lengths[filter] = read_dst_table(&mut reader, &DST_FILTER_CODING, values)?;
        }
        for table in 0..self.ptables.table_count {
            let values = &mut self.ptable_values[table * DST_MAX_PTABLE_LENGTH..][..DST_MAX_PTABLE_LENGTH];
            self.ptable_lengths[table] = read_dst_table(&mut reader, &DST_PTABLE_CODING, values)?;
        }
        Ok(DstFrameKind::Coded { arithmetic_bit: reader.position() })
    }
}
