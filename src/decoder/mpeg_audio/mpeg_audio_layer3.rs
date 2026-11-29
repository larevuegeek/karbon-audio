//! Couche III (MP3) : information annexe, réservoir de bits, facteurs d'échelle, Huffman et
//! requantification (en une passe), puis stéréo, synthèse hybride et banc polyphase.
//!
//! Les cas malformés suivent le décodeur de référence (Symphonia) : granules manquants du
//! réservoir remplacés par du silence, débordements de Huffman tolérés ou annulés de la même
//! manière, trame abandonnée (et réservoir vidé) sur une information annexe invalide.
//! Deux écarts voulus, conformes à la norme : les blocs mixtes sont décodés entièrement, et une
//! paire stéréo jointe aux types de blocs différents est décodée au lieu d'être abandonnée.

use super::mpeg_audio_header::{ChannelMode, FrameHeader};
use super::mpeg_audio_huffman::{
    BIG_VALUE_TABLES, FUSED_BITS, FUSED_ESCAPE, FUSED_PAIRS, FUSED_QUADS, FUSED_SLOW,
    HuffmanReader, LINBITS, QUAD_TABLES,
};
use super::mpeg_audio_hybrid::{Overlap, hybrid_synthesis, reorder_short};
use super::mpeg_audio_layer3_stereo::process_stereo;
use super::mpeg_audio_layer3_tables::{
    GAIN_OFFSET, LONG_BANDS, LSF_BAND_COUNTS, MIXED_BANDS, MIXED_SWITCH, POW43_LEN, PRETAB,
    SHORT_WINDOW_BANDS, SLEN, TABLES,
};
use super::mpeg_audio_synthesis::SynthesisFilter;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Capacité du réservoir de bits (main_data_begin ≤ 511 octets plus une trame).
const RESERVOIR_LEN: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum BlockType {
    #[default]
    Long,
    Start,
    Short,
    End,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct GranuleChannel {
    pub(super) part2_3_length: u32,
    pub(super) big_values: u32,
    pub(super) global_gain: i32,
    pub(super) scalefac_compress: u32,
    pub(super) block_type: BlockType,
    /// Bloc court mixte : deux sous-bandes longues puis des fenêtres courtes.
    pub(super) mixed: bool,
    /// Indicateur de bloc mixte brut : pour les blocs de début et de fin, les deux premières
    /// sous-bandes prennent la fenêtre normale (ISO/IEC 11172-3 § 2.4.3.4.10.3).
    pub(super) switch_point: bool,
    pub(super) table_select: [u8; 3],
    pub(super) subblock_gain: [i32; 3],
    pub(super) region1_start: usize,
    pub(super) region2_start: usize,
    pub(super) preflag: bool,
    pub(super) scalefac_scale: bool,
    pub(super) count1_table: usize,
    /// Long : 21 (22) facteurs. Court : 3 par bande (fenêtres entrelacées). Mixte : 8 (ou 6)
    /// longs puis les courts. Pour le canal droit en stéréo d'intensité : positions.
    pub(super) scalefacs: [u8; 39],
    /// Indice de la première raie de la zone nulle (rzero).
    pub(super) rzero: usize,
}

impl Default for GranuleChannel {
    fn default() -> Self {
        Self {
            part2_3_length: 0,
            big_values: 0,
            global_gain: 0,
            scalefac_compress: 0,
            block_type: BlockType::Long,
            mixed: false,
            switch_point: false,
            table_select: [0; 3],
            subblock_gain: [0; 3],
            region1_start: 0,
            region2_start: 0,
            preflag: false,
            scalefac_scale: false,
            count1_table: 0,
            scalefacs: [0; 39],
            rzero: 0,
        }
    }
}

impl GranuleChannel {
    pub(super) fn is_short(&self) -> bool {
        self.block_type == BlockType::Short
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SideInfo {
    main_data_begin: usize,
    scfsi: [[bool; 4]; 2],
    granules: [[GranuleChannel; 2]; 2],
}

pub(super) struct Layer3 {
    reservoir: Box<[u8; RESERVOIR_LEN]>,
    reservoir_len: usize,
    consumed: usize,
    /// Raies spectrales puis échantillons de sous-bandes : [granule][canal].
    samples: Box<[[[f32; 576]; 2]; 2]>,
    overlap: Box<[Overlap; 2]>,
    /// Instants de sous-bandes `[32 · t + sb]` d'un granule, entrée du banc polyphase.
    subbands: Box<[f32; 576]>,
    side: SideInfo,
}

impl Layer3 {
    pub(super) fn new() -> Self {
        Self {
            reservoir: Box::new([0; RESERVOIR_LEN]),
            reservoir_len: 0,
            consumed: 0,
            samples: Box::new([[[0.0; 576]; 2]; 2]),
            overlap: Box::new([[[0.0; 32]; 18]; 2]),
            subbands: Box::new([0.0; 576]),
            side: SideInfo::default(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.reservoir_len = 0;
        self.consumed = 0;
        *self.overlap = [[[0.0; 32]; 18]; 2];
    }

    /// Décode une trame complète (en-tête compris) vers `planes[canal][0..576 × granules]`.
    pub(super) fn decode(
        &mut self,
        frame: &[u8],
        header: &FrameHeader,
        synthesis: &mut [SynthesisFilter; 2],
        planes: &mut [Vec<f32>],
    ) -> io::Result<()> {
        let body = frame
            .get(header.header_len()..)
            .ok_or_else(|| invalid_data("Trame MPEG trop courte"))?;
        self.side = SideInfo::default();
        let side_len = header.side_info_len();
        if let Err(error) = read_side_info(body, header, &mut self.side) {
            self.reservoir_len = 0;
            self.consumed = 0;
            return Err(error);
        }
        let payload = body.get(side_len..).unwrap_or(&[]);
        let underflow = self.fill_reservoir(payload, self.side.main_data_begin)?;
        match self.read_main_data(header, 8 * underflow) {
            Ok(length) => self.consumed = (self.consumed + length).min(self.reservoir_len),
            Err(error) => {
                self.reservoir_len = 0;
                self.consumed = 0;
                return Err(error);
            }
        }

        let tables = &*TABLES;
        let channels = header.channels();
        for granule in 0..header.granules() {
            let [left, right] = &mut self.samples[granule];
            let [channel_left, channel_right] = &mut self.side.granules[granule];
            if channels == 2 {
                if header.mode == ChannelMode::JointStereo && header.mode_extension != 0 {
                    process_stereo(header, channel_left, channel_right, left, right, tables);
                }
            }
            for channel in 0..channels {
                let info = &mut self.side.granules[granule][channel];
                let samples = &mut self.samples[granule][channel];
                let mut limit = info.rzero;
                if info.is_short() {
                    limit = reorder_short(header, info, samples);
                }
                hybrid_synthesis(
                    info,
                    samples,
                    limit,
                    &mut self.overlap[channel],
                    &mut self.subbands,
                    tables,
                );
                synthesis[channel].synthesize(
                    &self.subbands[..],
                    18,
                    &mut planes[channel][576 * granule..576 * (granule + 1)],
                );
            }
        }
        Ok(())
    }

    /// Ajoute les données principales de la trame au réservoir ; renvoie le nombre d'octets
    /// manquants si main_data_begin désigne des octets absents (début de flux, déplacement).
    fn fill_reservoir(&mut self, payload: &[u8], main_data_begin: usize) -> io::Result<usize> {
        let end = main_data_begin + payload.len();
        if end > RESERVOIR_LEN {
            return Err(invalid_data("Réservoir de bits MPEG dépassé"));
        }
        let unread = self.reservoir_len - self.consumed;
        let underflow = if main_data_begin <= unread {
            self.reservoir
                .copy_within(self.reservoir_len - main_data_begin..self.reservoir_len, 0);
            self.reservoir[main_data_begin..end].copy_from_slice(payload);
            self.reservoir_len = end;
            0
        } else {
            self.reservoir
                .copy_within(self.reservoir_len - unread..self.reservoir_len, 0);
            self.reservoir[unread..unread + payload.len()].copy_from_slice(payload);
            self.reservoir_len = unread + payload.len();
            main_data_begin - unread
        };
        self.consumed = 0;
        Ok(underflow)
    }

    /// Facteurs d'échelle et raies de chaque granule et canal ; renvoie les octets consommés.
    fn read_main_data(&mut self, header: &FrameHeader, underflow_bits: usize) -> io::Result<usize> {
        let tables = &*TABLES;
        let main_data = &self.reservoir[..self.reservoir_len];
        let mut begin = 0usize;
        let mut skipped = 0usize;
        let intensity = header.mode == ChannelMode::JointStereo && header.mode_extension & 1 != 0;
        for granule in 0..header.granules() {
            if skipped < underflow_bits {
                // Données du granule absentes du réservoir : silence.
                for channel in 0..header.channels() {
                    self.samples[granule][channel].fill(0.0);
                    self.side.granules[granule][channel].rzero = 0;
                    skipped += self.side.granules[granule][channel].part2_3_length as usize;
                }
                if skipped > underflow_bits {
                    begin = skipped - underflow_bits;
                }
                continue;
            }
            for channel in 0..header.channels() {
                let byte = begin >> 3;
                let Some(data) = main_data.get(byte..) else {
                    return Err(invalid_data(
                        "Position des données principales MPEG invalide",
                    ));
                };
                let mut reader = BitReader::new(data);
                reader.skip_bits(begin & 7)?;
                let part2 = if header.is_mpeg1() {
                    read_scalefactors_mpeg1(&mut reader, granule, channel, &mut self.side)?
                } else {
                    let info = &mut self.side.granules[granule][channel];
                    read_scalefactors_lsf(&mut reader, channel > 0 && intensity, info)?
                };
                let info = &mut self.side.granules[granule][channel];
                let total = info.part2_3_length as usize;
                if part2 > total {
                    return Err(invalid_data("part2_3_length MPEG invalide"));
                }
                let position = reader.position();
                let bands = band_gains(header, info, tables);
                info.rzero = read_spectrum(
                    data,
                    position,
                    info,
                    &bands,
                    total - part2,
                    &mut self.samples[granule][channel],
                    tables,
                )?;
                begin += total;
            }
        }
        Ok(begin.div_ceil(8))
    }
}

fn read_side_info(body: &[u8], header: &FrameHeader, side: &mut SideInfo) -> io::Result<()> {
    let mut reader = BitReader::new(body);
    let channels = header.channels();
    if header.is_mpeg1() {
        side.main_data_begin = reader.read_bits(9)? as usize;
        reader.skip_bits(if channels == 1 { 5 } else { 3 })?;
        for scfsi in &mut side.scfsi[..channels] {
            for band in scfsi.iter_mut() {
                *band = reader.read_bit()?;
            }
        }
    } else {
        side.main_data_begin = reader.read_bits(8)? as usize;
        reader.skip_bits(if channels == 1 { 1 } else { 2 })?;
    }
    for granule in &mut side.granules[..header.granules()] {
        for info in &mut granule[..channels] {
            read_granule_info(&mut reader, header, info)?;
        }
    }
    Ok(())
}

fn read_granule_info(
    reader: &mut BitReader<'_>,
    header: &FrameHeader,
    info: &mut GranuleChannel,
) -> io::Result<()> {
    info.part2_3_length = reader.read_bits(12)?;
    info.big_values = reader.read_bits(9)?;
    if info.big_values > 288 {
        return Err(invalid_data("big_values MPEG supérieur à 288"));
    }
    info.global_gain = reader.read_bits(8)? as i32;
    info.scalefac_compress = reader.read_bits(if header.is_mpeg1() { 4 } else { 9 })?;
    let rate = header.sample_rate_index;
    if reader.read_bit()? {
        // Changement de fenêtre : deux régions seulement, limites implicites.
        let block_type = reader.read_bits(2)?;
        let mixed = reader.read_bit()?;
        info.block_type = match block_type {
            1 => BlockType::Start,
            2 => BlockType::Short,
            3 => BlockType::End,
            _ => return Err(invalid_data("block_type MPEG invalide")),
        };
        info.switch_point = mixed;
        info.mixed = mixed && info.block_type == BlockType::Short;
        for select in &mut info.table_select[..2] {
            *select = reader.read_bits(5)? as u8;
        }
        for gain in &mut info.subblock_gain {
            *gain = reader.read_bits(3)? as i32;
        }
        info.region1_start = if rate >= 6 {
            let count = if info.block_type == BlockType::Short && !info.mixed {
                6
            } else {
                8
            };
            LONG_BANDS[rate][count]
        } else if header.is_mpeg1() || block_type == 2 {
            36
        } else {
            54
        };
        info.region2_start = 576;
    } else {
        info.block_type = BlockType::Long;
        for select in &mut info.table_select {
            *select = reader.read_bits(5)? as u8;
        }
        let region0 = reader.read_bits(4)? as usize + 1;
        let region1 = reader.read_bits(3)? as usize + region0 + 1;
        info.region1_start = LONG_BANDS[rate][region0];
        info.region2_start = if region1 <= 22 {
            LONG_BANDS[rate][region1]
        } else {
            576
        };
    }
    info.preflag = header.is_mpeg1() && reader.read_bit()?;
    info.scalefac_scale = reader.read_bit()?;
    info.count1_table = reader.read_bits(1)? as usize;
    Ok(())
}

/// Facteurs d'échelle MPEG-1 ; renvoie le nombre de bits lus (part2).
fn read_scalefactors_mpeg1(
    reader: &mut BitReader<'_>,
    granule: usize,
    channel: usize,
    side: &mut SideInfo,
) -> io::Result<usize> {
    let scfsi = side.scfsi[channel];
    let previous = side.granules[0][channel].scalefacs;
    let info = &mut side.granules[granule][channel];
    let (slen1, slen2) = SLEN[info.scalefac_compress as usize];
    let mut bits = 0usize;
    if info.is_short() {
        let count = if info.mixed { 8 + 3 * 3 } else { 6 * 3 };
        if slen1 > 0 {
            for value in &mut info.scalefacs[..count] {
                *value = reader.read_bits(slen1)? as u8;
            }
            bits += count * slen1 as usize;
        }
        if slen2 > 0 {
            for value in &mut info.scalefacs[count..count + 18] {
                *value = reader.read_bits(slen2)? as u8;
            }
            bits += 18 * slen2 as usize;
        }
    } else {
        const GROUPS: [(usize, usize); 4] = [(0, 6), (6, 11), (11, 16), (16, 21)];
        for (group, &(start, end)) in GROUPS.iter().enumerate() {
            let slen = if group < 2 { slen1 } else { slen2 };
            if granule > 0 && scfsi[group] {
                // Facteurs partagés avec le premier granule.
                info.scalefacs[start..end].copy_from_slice(&previous[start..end]);
            } else if slen > 0 {
                for value in &mut info.scalefacs[start..end] {
                    *value = reader.read_bits(slen)? as u8;
                }
                bits += slen as usize * (end - start);
            }
        }
    }
    Ok(bits)
}

/// Facteurs d'échelle MPEG-2/2.5 (ISO/IEC 13818-3 § 2.4.3.2) ; renvoie le nombre de bits lus.
fn read_scalefactors_lsf(
    reader: &mut BitReader<'_>,
    intensity_channel: bool,
    info: &mut GranuleChannel,
) -> io::Result<usize> {
    let block = match (info.is_short(), info.mixed) {
        (true, true) => 2,
        (true, false) => 1,
        _ => 0,
    };
    let (slen, case) = if intensity_channel {
        let compress = info.scalefac_compress >> 1;
        match compress {
            0..=179 => (
                [compress / 36, (compress % 36) / 6, (compress % 36) % 6, 0],
                0,
            ),
            180..=243 => {
                let value = compress - 180;
                ([(value % 64) >> 4, (value % 16) >> 2, value % 4, 0], 1)
            }
            _ => {
                let value = compress - 244;
                ([value / 3, value % 3, 0, 0], 2)
            }
        }
    } else {
        let compress = info.scalefac_compress;
        info.preflag = compress >= 500;
        match compress {
            0..=399 => (
                [
                    (compress >> 4) / 5,
                    (compress >> 4) % 5,
                    (compress % 16) >> 2,
                    compress % 4,
                ],
                3,
            ),
            400..=499 => {
                let value = compress - 400;
                ([(value >> 2) / 5, (value >> 2) % 5, value % 4, 0], 4)
            }
            _ => {
                let value = compress - 500;
                ([value / 3, value % 3, 0, 0], 5)
            }
        }
    };
    let mut bits = 0usize;
    let mut start = 0usize;
    for (&length, &count) in slen.iter().zip(&LSF_BAND_COUNTS[case][block]) {
        if length > 0 {
            let Some(values) = info.scalefacs.get_mut(start..start + count) else {
                return Err(invalid_data("Facteurs d'échelle MPEG trop nombreux"));
            };
            for value in values {
                *value = reader.read_bits(length)? as u8;
            }
            bits += length as usize * count;
        }
        start += count;
    }
    Ok(bits)
}

/// Raies de Huffman requantifiées : signe · |x|^(4/3) · gain de la bande ; renvoie rzero.
/// `position` : premier bit de la zone (après les facteurs d'échelle) dans `data`.
fn read_spectrum(
    data: &[u8],
    position: usize,
    info: &GranuleChannel,
    bands: &BandGains,
    part3_bits: usize,
    samples: &mut [f32; 576],
    tables: &super::mpeg_audio_layer3_tables::Layer3Tables,
) -> io::Result<usize> {
    if part3_bits == 0 {
        samples.fill(0.0);
        return Ok(0);
    }
    let pow43: &[f32; POW43_LEN] = tables.pow43[..].try_into().unwrap();
    let mut reader = HuffmanReader::new(data, position);
    let end_bit = position + part3_bits;
    let big_values = 2 * info.big_values as usize;
    let regions = [
        info.region1_start.min(big_values),
        info.region2_start.min(big_values),
        big_values.min(576),
    ];
    let mut i = 0usize;
    // Bande courante : les limites de bandes sont paires, une paire n'en chevauche jamais deux.
    let mut band = 0usize;
    let mut band_end = usize::from(bands.ends[0]);
    let mut gain = bands.gains[0];
    for (region, &end) in regions.iter().enumerate() {
        let select = info.table_select[region] as usize;
        let Some(table) = &BIG_VALUE_TABLES[select] else {
            if i < end {
                samples[i..end].fill(0.0);
                i = end;
            }
            continue;
        };
        let linbits = LINBITS[select];
        let Some(fused) = FUSED_PAIRS.get(select) else {
            return Err(invalid_data("Table de Huffman MPEG absente"));
        };
        while i < end && reader.position() < end_bit {
            while i >= band_end && band + 1 < bands.ends.len() {
                band += 1;
                band_end = usize::from(bands.ends[band]);
                gain = bands.gains[band];
            }
            reader.refill();
            let pair: &mut [f32; 2] = (&mut samples[i..i + 2]).try_into().unwrap();
            // Chemin rapide : code et signes en une consultation.
            let entry = fused[reader.peek(FUSED_BITS) as usize];
            if entry & (FUSED_SLOW | FUSED_ESCAPE) == 0 {
                reader.skip(u32::from(entry >> 10));
                pair[0] = signed(
                    pow43[usize::from(entry & 0x0F)] * gain,
                    u32::from((entry >> 8) & 1),
                );
                pair[1] = signed(
                    pow43[usize::from((entry >> 4) & 0x0F)] * gain,
                    u32::from((entry >> 9) & 1),
                );
                i += 2;
                continue;
            }
            let value = if entry & FUSED_SLOW == 0 {
                reader.skip(u32::from((entry >> 10) & 0x0F));
                ((entry & 0x0F) << 4 | (entry >> 4) & 0x0F) as u8
            } else {
                reader.code(table)?
            };
            let mut x = u32::from(value >> 4);
            let mut y = u32::from(value & 0x0F);
            // Échappement puis signe sans branchement : un bit de signe suit toute valeur non
            // nulle.
            if x == 15 {
                x += reader.bits(linbits);
            }
            pair[0] = signed(pow43[x as usize] * gain, reader.sign(x != 0));
            if y == 15 {
                y += reader.bits(linbits);
            }
            pair[1] = signed(pow43[y as usize] * gain, reader.sign(y != 0));
            i += 2;
        }
    }

    let quads = &FUSED_QUADS[info.count1_table];
    while i <= 572 && reader.position() < end_bit {
        reader.refill();
        // Code de 6 bits au plus et 4 signes : toujours dans le motif combiné.
        let entry = quads[reader.peek(FUSED_BITS) as usize];
        if entry & FUSED_SLOW != 0 {
            reader.code(&QUAD_TABLES[info.count1_table])?;
            return Err(invalid_data("Code de Huffman MPEG invalide"));
        }
        reader.skip(u32::from(entry >> 10));
        let quad: &mut [f32; 4] = (&mut samples[i..i + 4]).try_into().unwrap();
        for (offset, sample) in quad.iter_mut().enumerate() {
            while i + offset >= band_end && band + 1 < bands.ends.len() {
                band += 1;
                band_end = usize::from(bands.ends[band]);
                gain = bands.gains[band];
            }
            let shift = 3 - offset;
            let nonzero = (entry >> shift) & 1;
            *sample = signed(
                f32::from(nonzero) * gain,
                u32::from((entry >> (4 + shift)) & 1),
            );
        }
        i += 4;
    }

    let read = reader.position();
    // Toute lecture au-delà du réservoir (bourrage compris) rend la trame invalide.
    if read.max(end_bit) > reader.len() {
        return Err(invalid_data("Données de Huffman MPEG au-delà du réservoir"));
    }
    if read > end_bit && i > big_values {
        // Dernier quadruplet lu au-delà de part3 : ce sont d'autres données, on l'annule.
        i -= 4;
    }
    samples[i..].fill(0.0);
    Ok(i)
}

/// Applique le bit de signe (bit 31) à une valeur positive ou nulle.
#[inline(always)]
fn signed(magnitude: f32, sign: u32) -> f32 {
    f32::from_bits(magnitude.to_bits() | (sign << 31))
}

/// Gain de chaque bande : 2^((global_gain − 210 − 8·subblock_gain) / 4 − facteur d'échelle),
/// appliqué aux raies pendant le décodage de Huffman.
pub(super) struct BandGains {
    /// Fin (exclue) de chaque bande, dans l'ordre des raies du flux.
    ends: [u16; 40],
    gains: [f32; 40],
}

fn band_gains(
    header: &FrameHeader,
    info: &GranuleChannel,
    tables: &super::mpeg_audio_layer3_tables::Layer3Tables,
) -> BandGains {
    let rate = header.sample_rate_index;
    let shift = if info.scalefac_scale { 2 } else { 1 };
    let gain = info.global_gain - 210;
    let factor = |exponent: i32| tables.gain[(exponent + GAIN_OFFSET).clamp(0, 399) as usize];
    let mut result = BandGains {
        ends: [576; 40],
        gains: [0.0; 40],
    };
    let mut count = 0;
    let mut push = |end: usize, value: f32| {
        result.ends[count] = end as u16;
        result.gains[count] = value;
        count += 1;
    };
    let long = |bands: &[usize], push: &mut dyn FnMut(usize, f32)| {
        for (band, pair) in bands.windows(2).enumerate() {
            let pre = if info.preflag { PRETAB[band] } else { 0 };
            let b = i32::from((info.scalefacs[band] + pre) << shift);
            push(pair[1], factor(gain - b));
        }
    };
    let short = |bands: &[usize], first: usize, push: &mut dyn FnMut(usize, f32)| {
        for (band, pair) in bands.windows(2).enumerate() {
            let window = gain - 8 * info.subblock_gain[band % 3];
            let b = i32::from(info.scalefacs[first + band] << shift);
            push(pair[1], factor(window - b));
        }
    };
    if !info.is_short() {
        long(&LONG_BANDS[rate], &mut push);
    } else if !info.mixed {
        short(&SHORT_WINDOW_BANDS[rate][..], 0, &mut push);
    } else {
        let bands = &MIXED_BANDS[rate];
        let switch = MIXED_SWITCH[rate];
        long(&bands[..=switch], &mut push);
        short(&bands[switch..], switch, &mut push);
    }
    result
}
