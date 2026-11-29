//! Encodeur FLAC maison : blocs fixes de 4096, stéréo décorrélée au choix, prédicteurs
//! fixes et LPC, résidus Rice partitionnés. Réglage proche de `flac -5`.
//! Les trames sont produites une à une : utilisable en flux (HTTP) comme vers un fichier.

use super::flac_lpc::{MAX_LPC_ORDER, autocorrelation, levinson, quantize, tukey_window};
use crate::decoder::flac::{crc8, crc16};
use crate::decoder::md5::Md5;
use crate::util::bit_writer::BitWriter;
use std::io;

pub const FLAC_BLOCK_SIZE: usize = 4096;
const MAX_PARTITION_ORDER: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacEncoderSettings {
    pub sample_rate: u32,
    pub channels: u16,
    /// Profondeur des entiers fournis (4 à 32), alignés à droite.
    pub bits_per_sample: u8,
    /// Nombre total d'échantillons par canal si connu (écrit dans STREAMINFO).
    pub total_frames: Option<u64>,
    /// Ordre LPC maximal (0 : prédicteurs fixes seulement).
    pub max_lpc_order: usize,
}

impl FlacEncoderSettings {
    pub fn new(sample_rate: u32, channels: u16, bits_per_sample: u8) -> Self {
        Self {
            sample_rate,
            channels,
            bits_per_sample,
            total_frames: None,
            // 12 au-delà de 48 kHz, comme les réglages courants de libFLAC.
            max_lpc_order: if sample_rate > 48_000 { 12 } else { 8 },
        }
    }
}

/// Affectation stéréo d'une trame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stereo {
    Independent,
    LeftSide,
    SideRight,
    MidSide,
}

pub struct FlacEncoder {
    settings: FlacEncoderSettings,
    /// Échantillons en attente d'un bloc complet, un plan par canal.
    pending: Vec<Vec<i32>>,
    frame_number: u64,
    samples_written: u64,
    md5: Md5,
    md5_bytes: Vec<u8>,
    writer: BitWriter,
    min_frame: u32,
    max_frame: u32,
    // Espaces de travail réutilisés d'une trame à l'autre.
    window: Vec<f64>,
    scratch: Vec<f64>,
    residual: Vec<i32>,
    side: Vec<i32>,
    mid: Vec<i32>,
    side_wide: Vec<i64>,
    shifted: Vec<i32>,
    /// Corps de sous-trame en cours d'essai et meilleur corps retenu.
    candidate: BitWriter,
    best: BitWriter,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl FlacEncoder {
    pub fn new(settings: FlacEncoderSettings) -> io::Result<Self> {
        if !(1..=8).contains(&settings.channels) {
            return Err(invalid("FLAC accepte de 1 à 8 canaux"));
        }
        if !(4..=32).contains(&settings.bits_per_sample) {
            return Err(invalid("FLAC accepte de 4 à 32 bits"));
        }
        if settings.sample_rate == 0 || settings.sample_rate >= 1 << 20 {
            return Err(invalid("Fréquence FLAC hors limites"));
        }
        let channels = usize::from(settings.channels);
        Ok(Self {
            settings: FlacEncoderSettings {
                max_lpc_order: settings.max_lpc_order.min(MAX_LPC_ORDER),
                ..settings
            },
            pending: vec![Vec::with_capacity(FLAC_BLOCK_SIZE); channels],
            frame_number: 0,
            samples_written: 0,
            md5: Md5::new(),
            md5_bytes: Vec::new(),
            writer: BitWriter::with_capacity(FLAC_BLOCK_SIZE * channels * 4),
            min_frame: u32::MAX,
            max_frame: 0,
            window: tukey_window(FLAC_BLOCK_SIZE, 0.5),
            scratch: Vec::with_capacity(FLAC_BLOCK_SIZE),
            residual: vec![0; FLAC_BLOCK_SIZE],
            side: vec![0; FLAC_BLOCK_SIZE],
            mid: vec![0; FLAC_BLOCK_SIZE],
            side_wide: vec![0; FLAC_BLOCK_SIZE],
            shifted: Vec::with_capacity(FLAC_BLOCK_SIZE),
            candidate: BitWriter::with_capacity(FLAC_BLOCK_SIZE * 5),
            best: BitWriter::with_capacity(FLAC_BLOCK_SIZE * 5),
        })
    }

    /// En-tête du fichier : signature et STREAMINFO (MD5 inconnu tant que le flux n'est pas fini).
    pub fn header(&self) -> Vec<u8> {
        let mut bytes = b"fLaC".to_vec();
        bytes.push(0x80); // dernier bloc, type STREAMINFO
        bytes.extend_from_slice(&[0, 0, 34]);
        bytes.extend_from_slice(&self.stream_info(false));
        bytes
    }

    /// Contenu de STREAMINFO ; `finished` : tailles de trames, total et MD5 définitifs.
    pub fn stream_info(&self, finished: bool) -> [u8; 34] {
        let mut info = [0u8; 34];
        let block = FLAC_BLOCK_SIZE as u16;
        info[0..2].copy_from_slice(&block.to_be_bytes());
        info[2..4].copy_from_slice(&block.to_be_bytes());
        if finished && self.max_frame > 0 {
            info[4..7].copy_from_slice(&self.min_frame.to_be_bytes()[1..]);
            info[7..10].copy_from_slice(&self.max_frame.to_be_bytes()[1..]);
        }
        let total = if finished {
            self.samples_written
        } else {
            self.settings.total_frames.unwrap_or(0)
        };
        let packed = (u64::from(self.settings.sample_rate) << 44)
            | (u64::from(self.settings.channels - 1) << 41)
            | (u64::from(self.settings.bits_per_sample - 1) << 36)
            | (total & 0x0F_FFFF_FFFF);
        info[10..18].copy_from_slice(&packed.to_be_bytes());
        info
    }

    /// STREAMINFO final avec MD5, à réécrire en tête de fichier si la sortie le permet.
    pub fn finished_stream_info(&mut self) -> [u8; 34] {
        let mut info = self.stream_info(true);
        let md5 = std::mem::replace(&mut self.md5, Md5::new()).finish();
        info[18..34].copy_from_slice(&md5);
        info
    }

    /// Ajoute des échantillons planaires ; les trames complètes sont ajoutées à `output`.
    pub fn write(&mut self, planes: &[&[i32]], output: &mut Vec<u8>) -> io::Result<()> {
        let frames = planes.first().map_or(0, |plane| plane.len());
        if planes.len() != usize::from(self.settings.channels) || planes.iter().any(|plane| plane.len() != frames) {
            return Err(invalid("Plans FLAC incohérents avec les réglages"));
        }
        let mut offset = 0;
        while offset < frames {
            let room = FLAC_BLOCK_SIZE - self.pending[0].len();
            let take = room.min(frames - offset);
            for (pending, plane) in self.pending.iter_mut().zip(planes) {
                pending.extend_from_slice(&plane[offset..offset + take]);
            }
            offset += take;
            if self.pending[0].len() == FLAC_BLOCK_SIZE {
                self.encode_pending(output);
            }
        }
        Ok(())
    }

    /// Termine le flux : dernière trame partielle.
    pub fn finish(&mut self, output: &mut Vec<u8>) {
        if !self.pending[0].is_empty() {
            self.encode_pending(output);
        }
    }

    fn encode_pending(&mut self, output: &mut Vec<u8>) {
        let pending = std::mem::take(&mut self.pending);
        let block = pending[0].len();
        self.update_md5(&pending, block);
        let start = output.len();
        self.encode_frame(&pending, block, output);
        let length = (output.len() - start) as u32;
        self.min_frame = self.min_frame.min(length);
        self.max_frame = self.max_frame.max(length);
        self.samples_written += block as u64;
        self.frame_number += 1;
        self.pending = pending;
        for plane in &mut self.pending {
            plane.clear();
        }
    }

    fn update_md5(&mut self, planes: &[Vec<i32>], block: usize) {
        let width = usize::from(self.settings.bits_per_sample).div_ceil(8);
        self.md5_bytes.clear();
        for frame in 0..block {
            for plane in planes {
                self.md5_bytes.extend_from_slice(&plane[frame].to_le_bytes()[..width]);
            }
        }
        self.md5.update(&self.md5_bytes);
    }

    fn encode_frame(&mut self, planes: &[Vec<i32>], block: usize, output: &mut Vec<u8>) {
        let bits = u32::from(self.settings.bits_per_sample);
        let stereo = if planes.len() == 2 {
            self.choose_stereo(&planes[0][..block], &planes[1][..block], bits)
        } else {
            Stereo::Independent
        };

        let mut writer = std::mem::replace(&mut self.writer, BitWriter::with_capacity(0));
        writer.clear();
        self.write_frame_header(&mut writer, block, stereo);

        match stereo {
            Stereo::Independent => {
                for plane in planes {
                    self.encode_subframe(&mut writer, &plane[..block], bits);
                }
            }
            _ => {
                let (left, right) = (&planes[0][..block], &planes[1][..block]);
                // side = gauche - droite (bits + 1), mid = (gauche + droite) >> 1.
                let mut side = std::mem::take(&mut self.side);
                let mut mid = std::mem::take(&mut self.mid);
                side.resize(block, 0);
                mid.resize(block, 0);
                let wide_side = bits == 32;
                for index in 0..block {
                    let (l, r) = (i64::from(left[index]), i64::from(right[index]));
                    self.side_wide[index] = l - r;
                    side[index] = (l - r) as i32;
                    mid[index] = ((l + r) >> 1) as i32;
                }
                let side_bits = bits + 1;
                match stereo {
                    Stereo::LeftSide => {
                        self.encode_subframe(&mut writer, left, bits);
                        self.encode_side(&mut writer, &side[..block], side_bits, wide_side);
                    }
                    Stereo::SideRight => {
                        self.encode_side(&mut writer, &side[..block], side_bits, wide_side);
                        self.encode_subframe(&mut writer, right, bits);
                    }
                    _ => {
                        self.encode_subframe(&mut writer, &mid[..block], bits);
                        self.encode_side(&mut writer, &side[..block], side_bits, wide_side);
                    }
                }
                self.side = side;
                self.mid = mid;
            }
        }

        writer.align_and_flush();
        let crc = crc16(writer.bytes());
        writer.bytes_mut().extend_from_slice(&crc.to_be_bytes());
        output.extend_from_slice(writer.bytes());
        self.writer = writer;
    }

    /// Canal side d'un flux 32 bits : 33 bits, toujours en verbatim (cas rarissime).
    fn encode_side(&mut self, writer: &mut BitWriter, side: &[i32], side_bits: u32, wide: bool) {
        if wide {
            writer.write(0b0000_0010, 8); // remplissage, type VERBATIM, pas de bits inutilisés
            for &value in &self.side_wide[..side.len()] {
                writer.write_u64(value as u64 & ((1u64 << 33) - 1), 33);
            }
        } else {
            self.encode_subframe(writer, side, side_bits);
        }
    }

    /// Choix stéréo par estimation rapide : somme des résidus d'ordre 2 de chaque canal.
    fn choose_stereo(&self, left: &[i32], right: &[i32], bits: u32) -> Stereo {
        if bits == 32 {
            return Stereo::Independent;
        }
        let l = second_order_cost(left.len(), |index| i64::from(left[index]));
        let r = second_order_cost(left.len(), |index| i64::from(right[index]));
        let s = second_order_cost(left.len(), |index| i64::from(left[index]) - i64::from(right[index]));
        let m = second_order_cost(left.len(), |index| {
            (i64::from(left[index]) + i64::from(right[index])) >> 1
        });
        let options = [
            (l + r, Stereo::Independent),
            (l + s, Stereo::LeftSide),
            (s + r, Stereo::SideRight),
            (m + s, Stereo::MidSide),
        ];
        options.iter().min_by_key(|(cost, _)| *cost).unwrap().1
    }

    fn write_frame_header(&self, writer: &mut BitWriter, block: usize, stereo: Stereo) {
        let start_len = writer.bit_len();
        debug_assert_eq!(start_len, 0);
        writer.write(0xFFF8 >> 1, 15); // synchronisation + bit réservé
        writer.write(0, 1); // blocs de taille fixe
        let (block_code, block_extra) = match block {
            192 => (1, None),
            576 | 1152 | 2304 | 4608 => (2 + (block / 576).trailing_zeros(), None),
            256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768 => {
                (8 + (block / 256).trailing_zeros(), None)
            }
            1..=256 => (6, Some((block as u32 - 1, 8))),
            _ => (7, Some((block as u32 - 1, 16))),
        };
        writer.write(block_code, 4);
        let rate_code = match self.settings.sample_rate {
            88_200 => 1,
            176_400 => 2,
            192_000 => 3,
            8_000 => 4,
            16_000 => 5,
            22_050 => 6,
            24_000 => 7,
            32_000 => 8,
            44_100 => 9,
            48_000 => 10,
            96_000 => 11,
            _ => 0, // fréquence de STREAMINFO
        };
        writer.write(rate_code, 4);
        let channel_code = match stereo {
            Stereo::Independent => u32::from(self.settings.channels - 1),
            Stereo::LeftSide => 8,
            Stereo::SideRight => 9,
            Stereo::MidSide => 10,
        };
        writer.write(channel_code, 4);
        let bits_code = match self.settings.bits_per_sample {
            8 => 1,
            12 => 2,
            16 => 4,
            20 => 5,
            24 => 6,
            32 => 7,
            _ => 0,
        };
        writer.write(bits_code, 3);
        writer.write(0, 1);
        // Numéro de trame en « UTF-8 » étendu.
        let number = self.frame_number;
        if number < 0x80 {
            writer.write(number as u32, 8);
        } else {
            let bits_needed = 64 - number.leading_zeros();
            let mut extra = 1;
            while 6 * extra + (6 - extra) < bits_needed as usize {
                extra += 1;
            }
            let first_bits = 6 - extra;
            let lead = (0xFF00u32 >> (extra + 1)) & 0xFF;
            writer.write(lead | (number >> (6 * extra)) as u32 & ((1 << first_bits) - 1), 8);
            for index in (0..extra).rev() {
                writer.write(0x80 | ((number >> (6 * index)) & 0x3F) as u32, 8);
            }
        }
        if let Some((value, count)) = block_extra {
            writer.write(value, count);
        }
        writer.align_and_flush();
        let crc = crc8(writer.bytes());
        writer.write(u32::from(crc), 8);
    }

    fn encode_subframe(&mut self, writer: &mut BitWriter, samples: &[i32], bits: u32) {
        let block = samples.len();
        // Constante : un seul échantillon.
        if samples.iter().all(|&value| value == samples[0]) {
            write_subframe_header(writer, 0b000000, 0);
            writer.write_signed(samples[0], bits);
            return;
        }
        // Bits de poids faible toujours nuls (« wasted bits ») : retirés avant prédiction.
        let wasted = samples.iter().fold(0i32, |acc, &value| acc | value).trailing_zeros();
        let mut shifted = std::mem::take(&mut self.shifted);
        let samples = if wasted > 0 {
            shifted.clear();
            shifted.extend(samples.iter().map(|&value| value >> wasted));
            &shifted[..]
        } else {
            samples
        };
        let bits = bits - wasted;

        // Candidat retenu : type de sous-trame ; verbatim par défaut.
        let mut best: Option<u32> = None;
        let mut best_size = block * bits as usize;

        let max_fixed = 4.min(block - 1);
        let fixed_order = (0..=max_fixed)
            .min_by_key(|&order| fixed_residual_cost(samples, order))
            .unwrap_or(0);
        if let Some(size) = self.try_fixed(samples, fixed_order, bits) {
            if size < best_size {
                best_size = size;
                best = Some(0b001000 | fixed_order as u32);
                std::mem::swap(&mut self.candidate, &mut self.best);
            }
        }
        let max_order = self.settings.max_lpc_order.min(block - 1);
        if max_order > 0 && block >= 32 {
            if let Some((order, size)) = self.try_lpc(samples, max_order, bits) {
                if size < best_size {
                    best = Some(0b100000 | (order as u32 - 1));
                    std::mem::swap(&mut self.candidate, &mut self.best);
                }
            }
        }

        match best {
            Some(kind) => {
                write_subframe_header(writer, kind, wasted);
                writer.append(&self.best);
            }
            None => {
                write_subframe_header(writer, 0b000001, wasted);
                for &value in samples {
                    writer.write_signed(value, bits);
                }
            }
        }
        self.shifted = shifted;
    }

    /// Corps d'une sous-trame à prédicteur fixe dans `self.candidate` ; renvoie sa taille.
    fn try_fixed(&mut self, samples: &[i32], order: usize, bits: u32) -> Option<usize> {
        let block = samples.len();
        self.residual.resize(block, 0);
        for index in order..block {
            let s = |offset: usize| i64::from(samples[index - offset]);
            let prediction = match order {
                0 => 0,
                1 => s(1),
                2 => 2 * s(1) - s(2),
                3 => 3 * s(1) - 3 * s(2) + s(3),
                _ => 4 * s(1) - 6 * s(2) + 4 * s(3) - s(4),
            };
            self.residual[index] = i32::try_from(i64::from(samples[index]) - prediction).ok()?;
        }
        let candidate = &mut self.candidate;
        candidate.clear();
        for &value in &samples[..order] {
            candidate.write_signed(value, bits);
        }
        write_residual(candidate, &self.residual[order..block], block, order);
        Some(candidate.bit_len())
    }

    /// Corps d'une sous-trame LPC dans `self.candidate` ; renvoie (ordre, taille).
    fn try_lpc(&mut self, samples: &[i32], max_order: usize, bits: u32) -> Option<(usize, usize)> {
        let block = samples.len();
        if self.window.len() != block {
            self.window = tukey_window(block, 0.5);
        }
        let mut correlation = [0.0f64; MAX_LPC_ORDER + 1];
        autocorrelation(samples, &self.window, max_order, &mut self.scratch, &mut correlation);
        let mut coefficients = [[0.0f64; MAX_LPC_ORDER]; MAX_LPC_ORDER];
        let mut errors = [0.0f64; MAX_LPC_ORDER];
        let orders = levinson(&correlation, max_order, &mut coefficients, &mut errors);
        if orders == 0 {
            return None;
        }
        // Précision des coefficients : 13 bits gardent les flux 16 bits dans le chemin
        // rapide 32 bits des décodeurs (bits + précision + log2(ordre) <= 32).
        let precision: u32 = if bits <= 16 { 13 } else { 15 };
        // Ordre retenu : estimation des bits du résidu + coût des coefficients.
        let mut order = orders;
        let mut order_cost = f64::MAX;
        for candidate in 1..=orders {
            let error = errors[candidate - 1].max(1e-9) / block as f64;
            let per_sample = (0.5 * error.log2()).max(0.0);
            let cost = per_sample * (block - candidate) as f64
                + candidate as f64 * f64::from(precision + bits);
            if cost < order_cost {
                order_cost = cost;
                order = candidate;
            }
        }
        let mut quantized = [0i32; MAX_LPC_ORDER];
        let shift = quantize(&coefficients[order - 1][..order], precision, &mut quantized[..order])?;
        self.residual.resize(block, 0);
        for index in order..block {
            let mut sum = 0i64;
            for (offset, &coefficient) in quantized[..order].iter().enumerate() {
                sum += i64::from(coefficient) * i64::from(samples[index - 1 - offset]);
            }
            self.residual[index] = i32::try_from(i64::from(samples[index]) - (sum >> shift)).ok()?;
        }
        let candidate = &mut self.candidate;
        candidate.clear();
        for &value in &samples[..order] {
            candidate.write_signed(value, bits);
        }
        candidate.write(precision - 1, 4);
        candidate.write_signed(shift as i32, 5);
        for &coefficient in &quantized[..order] {
            candidate.write_signed(coefficient, precision);
        }
        write_residual(candidate, &self.residual[order..block], block, order);
        Some((order, candidate.bit_len()))
    }
}

fn write_subframe_header(writer: &mut BitWriter, kind: u32, wasted: u32) {
    writer.write(0, 1);
    writer.write(kind, 6);
    if wasted > 0 {
        writer.write(1, 1);
        writer.write_unary(wasted - 1);
    } else {
        writer.write(0, 1);
    }
}

/// Somme des résidus d'ordre 2 : estimation rapide du coût d'un canal.
fn second_order_cost(length: usize, sample: impl Fn(usize) -> i64) -> u64 {
    let mut total = 0u64;
    for index in 2..length {
        total += (sample(index) - 2 * sample(index - 1) + sample(index - 2)).unsigned_abs();
    }
    total
}

fn fixed_residual_cost(samples: &[i32], order: usize) -> u64 {
    let mut total = 0u64;
    for index in order..samples.len() {
        let s = |offset: usize| i64::from(samples[index - offset]);
        let value = match order {
            0 => s(0),
            1 => s(0) - s(1),
            2 => s(0) - 2 * s(1) + s(2),
            3 => s(0) - 3 * s(1) + 3 * s(2) - s(3),
            _ => s(0) - 4 * s(1) + 6 * s(2) - 4 * s(3) + s(4),
        };
        total += value.unsigned_abs();
    }
    total
}

#[inline(always)]
fn fold(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

/// Paramètre Rice optimal et coût en bits d'une partition (somme des valeurs repliées connue).
fn rice_cost(sum: u64, count: usize) -> (u32, u64) {
    if count == 0 {
        return (0, 0);
    }
    let mut best = (0, u64::MAX);
    // Le paramètre optimal est proche de log2(moyenne) : tester ce voisinage.
    let mean = sum / count as u64;
    let guess = if mean == 0 { 0 } else { 63 - mean.leading_zeros() };
    for parameter in guess.saturating_sub(1)..=(guess + 1).min(30) {
        let bits = count as u64 * (u64::from(parameter) + 1) + (sum >> parameter);
        if bits < best.1 {
            best = (parameter, bits);
        }
    }
    best
}

/// Résidu partitionné (RFC 9639, 9.2.7) : ordre de partition et paramètres au plus juste.
fn write_residual(writer: &mut BitWriter, residual: &[i32], block: usize, predictor_order: usize) {
    // Sommes par partition à l'ordre maximal, fusionnées ensuite pour les ordres inférieurs.
    let mut max_order = 0;
    while max_order < MAX_PARTITION_ORDER
        && block % (1 << (max_order + 1)) == 0
        && block >> (max_order + 1) > predictor_order
    {
        max_order += 1;
    }
    let partitions = 1usize << max_order;
    let length = block >> max_order;
    let mut sums = [0u64; 1 << MAX_PARTITION_ORDER];
    let mut start = 0;
    for (partition, sum) in sums[..partitions].iter_mut().enumerate() {
        let end = (partition + 1) * length - predictor_order;
        *sum = residual[start..end].iter().map(|&value| u64::from(fold(value))).sum();
        start = end;
    }
    let mut best_order = 0;
    let mut best_bits = u64::MAX;
    let mut level_sums = sums;
    for order in (0..=max_order).rev() {
        let count = 1usize << order;
        let length = block >> order;
        let mut bits = 0u64;
        let mut escape_needed = false;
        for partition in 0..count {
            let samples = length - if partition == 0 { predictor_order } else { 0 };
            let (parameter, cost) = rice_cost(level_sums[partition], samples);
            escape_needed |= parameter > 14;
            bits += cost + 4;
        }
        if escape_needed {
            bits += count as u64;
        }
        if bits < best_bits {
            best_bits = bits;
            best_order = order;
        }
        if order > 0 {
            for partition in 0..count / 2 {
                level_sums[partition] = level_sums[2 * partition] + level_sums[2 * partition + 1];
            }
        }
    }
    // Recalcul des sommes à l'ordre retenu.
    let count = 1usize << best_order;
    let length = block >> best_order;
    let mut parameters = [0u32; 1 << MAX_PARTITION_ORDER];
    let mut start = 0;
    for (partition, parameter) in parameters[..count].iter_mut().enumerate() {
        let end = (partition + 1) * length - predictor_order;
        let sum: u64 = residual[start..end].iter().map(|&value| u64::from(fold(value))).sum();
        *parameter = rice_cost(sum, end - start).0;
        start = end;
    }
    let wide = parameters[..count].iter().any(|&parameter| parameter > 14);
    writer.write(u32::from(wide), 2);
    writer.write(best_order, 4);
    let parameter_bits = if wide { 5 } else { 4 };
    let mut start = 0;
    for (partition, &parameter) in parameters[..count].iter().enumerate() {
        let end = (partition + 1) * length - predictor_order;
        writer.write(parameter, parameter_bits);
        for &value in &residual[start..end] {
            writer.write_rice(fold(value), parameter);
        }
        start = end;
    }
}
