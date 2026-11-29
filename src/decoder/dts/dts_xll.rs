//! Extension sans perte XLL, DTS-HD Master Audio (ETSI TS 102 114, clause 8) : lecture d'une
//! trame (en-tête commun, en-têtes d'ensembles de canaux, table NAVI, données des bandes).
//! La reconstruction est dans `dts_xll_filter`.
//!
//! Une trame XLL peut déborder de son sous-flux (lissage du débit crête, « PBR ») : le reste
//! est gardé et complété par la composante XLL du sous-flux suivant. Si la synchronisation est
//! acquise au milieu d'une période de lissage, la trame suivante commence à
//! `nuExSSXLLSyncOffset` et attend `nuInitLLDecDlyFrames` sous-flux avant d'être décodée.
//! Les CRC de l'en-tête commun, des en-têtes d'ensembles et de la table NAVI sont vérifiés
//! (`dts_crc`) : un échec rejette la trame, rendue par le Core s'il y en a un. Les CRC
//! facultatifs des données de bande ne sont pas vérifiés ; un segment illisible est rendu nul
//! sans abandonner la trame.

use super::dts_crc::{CrcCheck, CrcKind};
use super::dts_exss::{ExssAsset, reader_at};
use super::dts_xll_chset::{HISTORY, HeaderContext, XllChannelSet, read_linear};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(super) const XLL_SYNC: u32 = 0x41A2_9547;
const MAX_CHSETS: usize = 16;
/// Tampon de lissage du débit crête (240 ko au plus, 7.5.3.4) et marge.
const PBR_BUFFER: usize = 240 * 1024 + 16 * 1024;

/// Résultat de la lecture d'une composante XLL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum XllStatus {
    Decoded,
    /// Pas encore de trame complète (synchronisation, délai initial).
    Waiting,
}

pub(super) struct XllDecoder {
    pbr: Vec<u8>,
    pbr_length: usize,
    pbr_delay: u32,
    hd_stream_id: Option<u8>,
    pub frame_size: usize,
    pub chset_count: usize,
    pub segments: usize,
    pub segment_samples_log2: u32,
    pub segment_samples: usize,
    pub frame_samples: usize,
    segment_size_bits: u32,
    band_crc: u32,
    pub scalable_lsbs: bool,
    mask_bits: u32,
    pub fixed_lsb_width: u32,
    pub chsets: Vec<XllChannelSet>,
    navi: Vec<usize>,
    pub band_count: usize,
    /// Ensembles dont au moins un canal est un résidu du Core.
    pub residual_chsets: usize,
    pub active_chsets: usize,
    pub crc: CrcCheck,
}

impl XllDecoder {
    pub(super) fn new() -> Self {
        Self {
            pbr: Vec::new(),
            pbr_length: 0,
            pbr_delay: 0,
            hd_stream_id: None,
            frame_size: 0,
            chset_count: 0,
            segments: 0,
            segment_samples_log2: 0,
            segment_samples: 0,
            frame_samples: 0,
            segment_size_bits: 0,
            band_crc: 0,
            scalable_lsbs: false,
            mask_bits: 0,
            fixed_lsb_width: 0,
            chsets: (0..MAX_CHSETS).map(|_| XllChannelSet::new()).collect(),
            navi: Vec::new(),
            band_count: 1,
            residual_chsets: 0,
            active_chsets: 0,
            crc: CrcCheck::default(),
        }
    }

    /// Oublie la trame en cours de lissage (déplacement).
    pub(super) fn reset(&mut self) {
        self.pbr_length = 0;
        self.pbr_delay = 0;
        self.hd_stream_id = None;
    }

    /// Lit la composante XLL `data` de l'actif `asset`.
    pub(super) fn parse(&mut self, data: &[u8], asset: &ExssAsset) -> io::Result<XllStatus> {
        if self.hd_stream_id != Some(asset.hd_stream_id) {
            self.pbr_length = 0;
            self.pbr_delay = 0;
            self.hd_stream_id = Some(asset.hd_stream_id);
        }
        if self.pbr_length > 0 {
            self.parse_buffered(data, asset)
        } else {
            self.parse_direct(data, asset)
        }
    }

    fn parse_direct(&mut self, data: &[u8], asset: &ExssAsset) -> io::Result<XllStatus> {
        let mut data = data;
        let mut status = self.parse_frame(data, asset)?;
        // Entrée au milieu d'une période de lissage : la trame suivante commence plus loin.
        if status == XllStatus::Waiting
            && asset.xll_sync_present
            && asset.xll_sync_offset < data.len()
        {
            data = &data[asset.xll_sync_offset..];
            if asset.xll_delay_frames > 0 {
                self.store(data, asset.xll_delay_frames)?;
                return Ok(XllStatus::Waiting);
            }
            status = self.parse_frame(data, asset)?;
        }
        if status == XllStatus::Waiting {
            return Ok(status);
        }
        if self.frame_size > data.len() {
            return Err(invalid_data("Trame XLL plus longue que sa composante"));
        }
        if self.frame_size < data.len() {
            self.store(&data[self.frame_size..], 0)?;
        }
        Ok(XllStatus::Decoded)
    }

    fn parse_buffered(&mut self, data: &[u8], asset: &ExssAsset) -> io::Result<XllStatus> {
        let result = self.append_and_parse(data, asset);
        if result.is_err() {
            self.pbr_length = 0;
            self.pbr_delay = 0;
        }
        result
    }

    fn append_and_parse(&mut self, data: &[u8], asset: &ExssAsset) -> io::Result<XllStatus> {
        if data.len() > PBR_BUFFER - self.pbr_length {
            return Err(invalid_data("Tampon de lissage XLL saturé"));
        }
        let length = self.pbr_length;
        self.pbr.resize(length + data.len(), 0);
        self.pbr[length..].copy_from_slice(data);
        self.pbr_length += data.len();
        if self.pbr_delay > 0 {
            self.pbr_delay -= 1;
            if self.pbr_delay > 0 {
                return Ok(XllStatus::Waiting);
            }
        }
        let buffer = std::mem::take(&mut self.pbr);
        let status = self.parse_frame(&buffer[..self.pbr_length], asset);
        self.pbr = buffer;
        if status? == XllStatus::Waiting {
            return Err(invalid_data("Synchronisation XLL perdue"));
        }
        if self.frame_size > self.pbr_length {
            return Err(invalid_data(
                "Trame XLL plus longue que le tampon de lissage",
            ));
        }
        if self.frame_size == self.pbr_length {
            self.pbr_length = 0;
        } else {
            self.pbr.copy_within(self.frame_size..self.pbr_length, 0);
            self.pbr_length -= self.frame_size;
        }
        Ok(XllStatus::Decoded)
    }

    fn store(&mut self, data: &[u8], delay: u32) -> io::Result<()> {
        if data.len() > PBR_BUFFER {
            return Err(invalid_data("Tampon de lissage XLL saturé"));
        }
        self.pbr.clear();
        self.pbr.extend_from_slice(data);
        self.pbr_length = data.len();
        self.pbr_delay = delay;
        Ok(())
    }

    /// Lit une trame en tête de `data` ; `Waiting` si elle ne commence pas par la
    /// synchronisation XLL.
    fn parse_frame(&mut self, data: &[u8], asset: &ExssAsset) -> io::Result<XllStatus> {
        let mut reader = BitReader::new(data);
        if reader.read_bits(32)? != XLL_SYNC {
            return Ok(XllStatus::Waiting);
        }
        let mut position = self.parse_common_header(&mut reader)?;
        if !self
            .crc
            .accept_range(CrcKind::XllHeader, data, 32, position)
        {
            return Err(invalid_data("CRC de l'en-tête XLL invalide"));
        }
        self.parse_channel_sets(data, &mut position, asset)?;
        let navi = position;
        position = self.parse_navi(data, position)?;
        if !self
            .crc
            .accept_range(CrcKind::XllNavi, data, navi, position)
        {
            return Err(invalid_data("CRC de la table NAVI XLL invalide"));
        }
        self.parse_bands(data, position)?;
        Ok(XllStatus::Decoded)
    }

    /// 8.3.1 ; renvoie la position du premier en-tête d'ensemble.
    fn parse_common_header(&mut self, reader: &mut BitReader) -> io::Result<usize> {
        let version = reader.read_bits(4)? + 1;
        if version > 1 {
            return Err(unsupported("Version XLL non prise en charge"));
        }
        let header_size = reader.read_bits(8)? as usize + 1;
        let size_bits = reader.read_bits(5)? + 1;
        let frame_size = reader.read_bits(size_bits)? as usize;
        if frame_size >= PBR_BUFFER {
            return Err(invalid_data("Taille de trame XLL invalide"));
        }
        self.frame_size = frame_size + 1;
        self.chset_count = reader.read_bits(4)? as usize + 1;
        let segments_log2 = reader.read_bits(4)?;
        self.segments = 1 << segments_log2;
        if self.segments > 1024 {
            return Err(invalid_data("Segments XLL trop nombreux"));
        }
        self.segment_samples_log2 = reader.read_bits(4)?;
        if self.segment_samples_log2 == 0 {
            return Err(invalid_data("Segments XLL trop courts"));
        }
        self.segment_samples = 1 << self.segment_samples_log2;
        if self.segment_samples > 512 {
            return Err(invalid_data("Segments XLL trop longs"));
        }
        let frame_samples_log2 = self.segment_samples_log2 + segments_log2;
        self.frame_samples = 1 << frame_samples_log2;
        if self.frame_samples > 65_536 {
            return Err(invalid_data("Trame XLL trop longue"));
        }
        self.segment_size_bits = reader.read_bits(5)? + 1;
        self.band_crc = reader.read_bits(2)?;
        self.scalable_lsbs = reader.read_bit()?;
        self.mask_bits = reader.read_bits(5)? + 1;
        self.fixed_lsb_width = if self.scalable_lsbs {
            reader.read_bits(4)?
        } else {
            0
        };
        if reader.position() > header_size * 8 {
            return Err(invalid_data("En-tête commun XLL tronqué"));
        }
        Ok(header_size * 8)
    }

    fn parse_channel_sets(
        &mut self,
        data: &[u8],
        position: &mut usize,
        asset: &ExssAsset,
    ) -> io::Result<()> {
        let context = HeaderContext {
            one_to_one: asset.one_to_one,
            chset_count: self.chset_count,
            mask_bits: self.mask_bits,
            segment_samples: self.segment_samples,
            segment_size_bits: self.segment_size_bits,
            band_crc: self.band_crc,
            scalable_lsbs: self.scalable_lsbs,
            frame_size: self.frame_size,
        };
        self.band_count = 0;
        self.residual_chsets = 0;
        let mut channels = 0;
        for index in 0..self.chset_count {
            let (before, rest) = self.chsets.split_at_mut(index);
            let chset = &mut rest[0];
            chset.hierarchy_offset = channels;
            // CRC de l'en-tête d'ensemble, de sa taille (10 bits) à son alignement.
            if self.crc.wanted(CrcKind::XllChannelSet) {
                let size = reader_at(data, *position)?.read_bits(10)? as usize + 1;
                let end = *position + size * 8;
                if !self
                    .crc
                    .accept_range(CrcKind::XllChannelSet, data, *position, end)
                {
                    return Err(invalid_data("CRC d'en-tête d'ensemble XLL invalide"));
                }
            }
            *position += chset.parse_header(data, *position, before.first(), &context)?;
            self.band_count = self.band_count.max(chset.band_count);
            if chset.hierarchical {
                channels += chset.channels;
            }
            if !chset.is_standalone() {
                self.residual_chsets += 1;
            }
        }
        // Coefficients des ensembles hiérarchiques ramenés à l'échelle des ensembles suivants.
        for index in (1..self.chset_count).rev() {
            if !self.chsets[index].is_hierarchical_downmix() {
                continue;
            }
            if let Some(next) = self.next_hierarchical_downmix(index) {
                let (low, high) = self.chsets.split_at_mut(next);
                prescale_downmix(&mut low[index], &high[0]);
            }
        }
        self.active_chsets = self.chset_count;
        Ok(())
    }

    /// Ensemble suivant dont le mixage hiérarchique inclut l'ensemble `index`.
    pub(super) fn next_hierarchical_downmix(&self, index: usize) -> Option<usize> {
        if !self.chsets[index].hierarchical {
            return None;
        }
        (index + 1..self.chset_count).find(|&next| self.chsets[next].is_hierarchical_downmix())
    }

    /// 8.4.2 : tailles des données par bande, segment et ensemble ; renvoie la position des
    /// données de bande (après l'alignement et le CRC).
    fn parse_navi(&mut self, data: &[u8], position: usize) -> io::Result<usize> {
        let entries = self.band_count * self.segments * self.chset_count;
        if entries > 1024 {
            return Err(invalid_data("Table NAVI XLL trop longue"));
        }
        let mut reader = reader_at(data, position)?;
        self.navi.clear();
        for band in 0..self.band_count {
            for _ in 0..self.segments {
                for chset in &self.chsets[..self.chset_count] {
                    let mut size = 0;
                    if chset.band_count > band {
                        size = reader.read_bits(self.segment_size_bits)? as usize;
                        if size >= self.frame_size {
                            return Err(invalid_data("Segment XLL trop long"));
                        }
                        size += 1;
                    }
                    self.navi.push(size);
                }
            }
        }
        let end = (position + reader.position()).div_ceil(8) * 8 + 16;
        Ok(end)
    }

    fn parse_bands(&mut self, data: &[u8], start: usize) -> io::Result<()> {
        let frame_samples = self.frame_samples;
        for chset in &mut self.chsets[..self.active_chsets] {
            chset.prepare_buffers(frame_samples);
        }
        let mut position = start;
        let mut entry = 0;
        for band in 0..self.band_count {
            for segment in 0..self.segments {
                for index in 0..self.chset_count {
                    let size = self.navi[entry];
                    entry += 1;
                    if self.chsets[index].band_count <= band {
                        continue;
                    }
                    let begin = position;
                    position += size * 8;
                    if position > data.len() * 8 {
                        return Err(invalid_data("Position NAVI XLL invalide"));
                    }
                    if index >= self.active_chsets {
                        continue;
                    }
                    let segment_samples = self.segment_samples;
                    let samples_log2 = self.segment_samples_log2;
                    let chset = &mut self.chsets[index];
                    let parsed = parse_band_data(
                        chset,
                        &data[..position / 8],
                        begin,
                        band,
                        segment,
                        segment_samples,
                        samples_log2,
                    );
                    if parsed.is_err() {
                        chset.clear_band(band, Some(segment), segment_samples);
                    }
                }
            }
        }
        if position > self.frame_size * 8 {
            return Err(invalid_data("Données XLL au-delà de la trame"));
        }
        Ok(())
    }
}

/// 8.5.2 : un segment d'une bande d'un ensemble, MSB puis LSB ; `data` s'arrête à la fin des
/// données de ce segment.
fn parse_band_data(
    chset: &mut XllChannelSet,
    data: &[u8],
    start: usize,
    band: usize,
    segment: usize,
    segment_samples: usize,
    samples_log2: u32,
) -> io::Result<()> {
    let mut reader = reader_at(data, start)?;
    let channels = chset.channels;
    let abits = chset.abits_bits;
    let coding = &mut chset.coding;
    let parameters = &chset.bands[band];
    if !(segment > 0 && reader.read_bit()?) {
        coding.common = reader.read_bit()?;
        let sets = if coding.common { 1 } else { channels };
        for set in 0..sets {
            coding.rice[set] = reader.read_bit()?;
            coding.hybrid_bits[set] = if !coding.common && coding.rice[set] && reader.read_bit()? {
                reader.read_bits(abits)? + 1
            } else {
                0
            };
        }
        for set in 0..sets {
            if segment == 0 {
                coding.bits_a[set] = reader.read_bits(abits)?;
                if !coding.rice[set] && coding.bits_a[set] > 0 {
                    coding.bits_a[set] += 1;
                }
                coding.samples_a[set] = if coding.common {
                    parameters.highest_order
                } else {
                    usize::from(parameters.adaptive_order[set])
                };
            } else {
                coding.bits_a[set] = 0;
                coding.samples_a[set] = 0;
            }
            coding.bits_b[set] = reader.read_bits(abits)?;
            if !coding.rice[set] && coding.bits_b[set] > 0 {
                coding.bits_b[set] += 1;
            }
        }
    }
    let coding = chset.coding;
    let offset = HISTORY + segment * segment_samples;
    for channel in 0..channels {
        let set = if coding.common { 0 } else { channel };
        let samples_a = coding.samples_a[set].min(segment_samples);
        let plane = &mut chset.bands[band].msb[channel][offset..offset + segment_samples];
        let (part_a, part_b) = plane.split_at_mut(samples_a);
        if !coding.rice[set] {
            read_linear_array(&mut reader, part_a, coding.bits_a[set])?;
            read_linear_array(&mut reader, part_b, coding.bits_b[set])?;
        } else {
            read_rice(&mut reader, coding.bits_a[set], part_a)?;
            if coding.hybrid_bits[set] > 0 {
                // Échantillons isolés codés en binaire, les autres en Rice.
                part_b.fill(0);
                let isolated = reader.read_bits(samples_log2)?;
                for _ in 0..isolated {
                    let location = reader.read_bits(samples_log2)? as usize;
                    *part_b
                        .get_mut(location)
                        .ok_or_else(|| invalid_data("Échantillon isolé XLL invalide"))? = -1;
                }
                for sample in part_b.iter_mut() {
                    *sample = if *sample == -1 {
                        read_linear(&mut reader, coding.hybrid_bits[set])?
                    } else {
                        let mut value = [0];
                        read_rice(&mut reader, coding.bits_b[set], &mut value)?;
                        value[0]
                    };
                }
            } else {
                read_rice(&mut reader, coding.bits_b[set], part_b)?;
            }
        }
    }
    // Historique du banc de recombinaison, au premier segment de la bande 1.
    if segment == 0 && band == 1 {
        let bits = reader.read_bits(5)? + 1;
        for history in &mut chset.decimator_history[..channels] {
            for value in &mut history[1..] {
                *value = read_signed_long(&mut reader, bits)?;
            }
        }
    }
    let band_end = data.len() * 8;
    let lsb_size = chset.bands[band].lsb_section_size;
    if lsb_size > 0 {
        let lsb_start = band_end
            .checked_sub(lsb_size * 8)
            .filter(|&lsb_start| lsb_start >= start + reader.position())
            .ok_or_else(|| invalid_data("Partie LSB XLL hors du segment"))?;
        let mut reader = reader_at(data, lsb_start)?;
        let offset = segment * segment_samples;
        let target = &mut chset.bands[band];
        for channel in 0..channels {
            let width = u32::from(target.scalable_lsbs[channel]);
            if width > 0 {
                for sample in &mut target.lsb[channel][offset..offset + segment_samples] {
                    *sample = reader.read_bits(width)? as i32;
                }
            }
        }
    } else if start + reader.position() > band_end {
        return Err(invalid_data("Segment XLL tronqué"));
    }
    Ok(())
}

/// Codes Rice repliés de paramètre `parameter` (0 à 31).
fn read_rice(reader: &mut BitReader, parameter: u32, output: &mut [i32]) -> io::Result<()> {
    if parameter <= 30 {
        return reader.read_rice_signed(parameter, output);
    }
    for sample in output {
        let folded = (reader.read_unary()? << parameter) | reader.read_bits(parameter)?;
        *sample = ((folded >> 1) as i32) ^ -((folded & 1) as i32);
    }
    Ok(())
}

fn read_linear_array(reader: &mut BitReader, output: &mut [i32], bits: u32) -> io::Result<()> {
    if bits == 0 {
        output.fill(0);
        return Ok(());
    }
    for sample in output {
        *sample = read_linear(reader, bits)?;
    }
    Ok(())
}

/// Entier signé de 1 à 32 bits.
fn read_signed_long(reader: &mut BitReader, bits: u32) -> io::Result<i32> {
    let value = reader.read_bits(bits)?;
    Ok(if bits == 32 {
        value as i32
    } else {
        ((value << (32 - bits)) as i32) >> (32 - bits)
    })
}

/// Coefficients de l'ensemble `chset` mis à l'échelle de l'ensemble `next` qui le mixe.
fn prescale_downmix(chset: &mut XllChannelSet, next: &XllChannelSet) {
    let channels = chset.channels;
    for target in 0..chset.hierarchy_offset.min(chset.downmix_scale.len()) {
        let scale = next.downmix_scale.get(target).copied().unwrap_or(0);
        let inverse = next.downmix_scale_inverse.get(target).copied().unwrap_or(0);
        chset.downmix_scale[target] = mul(chset.downmix_scale[target], scale, 15);
        chset.downmix_scale_inverse[target] = mul(chset.downmix_scale_inverse[target], inverse, 16);
        for channel in 0..channels {
            let Some(coefficient) = chset.downmix.get_mut(target * channels + channel) else {
                continue;
            };
            let scaled = mul(*coefficient, inverse, 16);
            let next_scale = next
                .downmix_scale
                .get(chset.hierarchy_offset + channel)
                .copied()
                .unwrap_or(0);
            *coefficient = mul(scaled, next_scale, 15);
        }
    }
}

/// `a·b / 2^bits` arrondi au plus proche, tronqué à 32 bits.
#[inline(always)]
pub(super) fn mul(a: i32, b: i32, bits: u32) -> i32 {
    ((i64::from(a) * i64::from(b) + (1 << (bits - 1))) >> bits) as i32
}

#[cfg(test)]
#[path = "dts_xll_tests.rs"]
mod tests;
