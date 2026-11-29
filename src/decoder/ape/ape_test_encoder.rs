//! Encodeur APE minimal (format 3.99) pour les tests : niveaux fast à insane, mono et stéréo,
//! 8 à 32 bits, trames silencieuses et pseudo-stéréo. Il inverse pas à pas le décodeur :
//! intégrateur et prédicteur, filtres NN du dernier au premier, puis codeur d'intervalle de
//! Subbotin. Les fichiers produits sont aussi décodés par FFmpeg pour valider l'ensemble.

use super::ape_crc::crc_samples;
use super::ape_nn_filter::filter_levels;
use super::ape_range_decoder::{ApeRice, COUNTS_3980};
use crate::decoder::md5::Md5;

const TOP: u32 = 1 << 31;
const SHIFT: u32 = 23;
const BOTTOM: u32 = 1 << 23;

/// Codeur d'intervalle de Subbotin, symétrique du décodeur.
struct RangeEncoder {
    low: u32,
    range: u32,
    buffer: u32,
    pending: u32,
    output: Vec<u8>,
}

impl RangeEncoder {
    fn new() -> Self {
        Self { low: 0, range: TOP, buffer: 0, pending: 0, output: Vec::new() }
    }

    fn normalize(&mut self) {
        while self.range <= BOTTOM {
            if self.low < 0xFF << SHIFT {
                self.output.push(self.buffer as u8);
                for _ in 0..self.pending {
                    self.output.push(0xFF);
                }
                self.pending = 0;
                self.buffer = (self.low >> SHIFT) & 0xFF;
            } else if self.low & TOP != 0 {
                self.output.push((self.buffer + 1) as u8);
                for _ in 0..self.pending {
                    self.output.push(0);
                }
                self.pending = 0;
                self.buffer = (self.low >> SHIFT) & 0xFF;
            } else {
                self.pending += 1;
            }
            self.low = (self.low << 8) & (TOP - 1);
            self.range <<= 8;
        }
    }

    fn encode(&mut self, width: u32, start: u32, total: u32) {
        self.normalize();
        let step = self.range / total;
        self.low += step * start;
        self.range = step * width;
    }

    fn encode_shift(&mut self, width: u32, start: u32, shift: u32) {
        self.normalize();
        let step = self.range >> shift;
        self.low += step * start;
        self.range = step * width;
    }

    fn finish(mut self) -> Vec<u8> {
        self.normalize();
        let last = (self.low >> SHIFT) + 1;
        if last > 0xFF {
            self.output.push((self.buffer + 1) as u8);
            for _ in 0..self.pending {
                self.output.push(0);
            }
        } else {
            self.output.push(self.buffer as u8);
            for _ in 0..self.pending {
                self.output.push(0xFF);
            }
        }
        self.output.push(last as u8);
        self.output.extend([0; 3]);
        self.output
    }
}

fn encode_value(encoder: &mut RangeEncoder, rice: &mut ApeRice, value: i32) {
    let folded = if value > 0 {
        (value as u32).wrapping_mul(2).wrapping_sub(1)
    } else {
        (value as u32).wrapping_neg().wrapping_mul(2)
    };
    let pivot = (rice.sum >> 5).max(1);
    let overflow = folded / pivot;
    let base = folded % pivot;
    if overflow >= 63 {
        encoder.encode_shift(1, 65535, 16);
        encoder.encode_shift(1, overflow >> 16, 16);
        encoder.encode_shift(1, overflow & 0xFFFF, 16);
    } else if overflow >= 21 {
        encoder.encode_shift(1, 65472 + overflow, 16);
    } else {
        let symbol = overflow as usize;
        encoder.encode_shift(COUNTS_3980[symbol + 1] - COUNTS_3980[symbol], COUNTS_3980[symbol], 16);
    }
    if pivot < 1 << 16 {
        encoder.encode(1, base, pivot);
    } else {
        let shift = 32 - (pivot >> 16).leading_zeros();
        encoder.encode(1, base >> shift, (pivot >> shift) + 1);
        encoder.encode(1, base & ((1 << shift) - 1), 1 << shift);
    }
    rice.update(folded);
}

/// Inverse d'un filtre NN : l'entrée est la sortie voulue moins la prédiction.
struct NnEncoder {
    order: usize,
    shift: u32,
    coefficients: Vec<i16>,
    history: Vec<i16>,
    steps: Vec<i16>,
    average: i32,
}

impl NnEncoder {
    fn new(order: usize, shift: u32) -> Self {
        Self {
            order,
            shift,
            coefficients: vec![0; order],
            history: vec![0; order],
            steps: vec![0; order],
            average: 0,
        }
    }

    fn encode(&mut self, data: &mut [i32]) {
        for value in data.iter_mut() {
            let output = *value;
            let base = self.history.len() - self.order;
            let mut dot = 0i32;
            for (coefficient, &past) in self.coefficients.iter().zip(&self.history[base..]) {
                dot = dot.wrapping_add(i32::from(*coefficient) * i32::from(past));
            }
            let input = output.wrapping_sub(dot.wrapping_add(1 << (self.shift - 1)) >> self.shift);
            let direction = -(input.signum() as i16);
            for (coefficient, &step) in self.coefficients.iter_mut().zip(&self.steps[base..]) {
                *coefficient = coefficient.wrapping_add(step.wrapping_mul(direction));
            }
            *value = input;
            self.history.push(output.clamp(-32768, 32767) as i16);
            let magnitude = i64::from(output.unsigned_abs());
            let average = i64::from(self.average);
            let step = if magnitude == 0 {
                0
            } else if magnitude > average * 3 {
                32
            } else if magnitude > average + average / 3 {
                16
            } else {
                8
            };
            self.steps.push(if output < 0 { step } else { -step });
            self.average += ((magnitude - average) / 16) as i32;
            let last = self.steps.len() - 1;
            for back in [1, 2, 8] {
                self.steps[last - back] >>= 1;
            }
        }
    }
}

fn sign(value: i32) -> i32 {
    (value > 0) as i32 - (value < 0) as i32
}

/// Inverse d'un étage de prédiction 3.95 (voir `ape_predictor`).
#[derive(Clone, Copy)]
struct StageEncoder {
    last: i32,
    output: i32,
    feed: i32,
    a: [i32; 4],
    b: [i32; 5],
    ca: [i32; 4],
    cb: [i32; 5],
}

impl StageEncoder {
    fn new() -> Self {
        Self { last: 0, output: 0, feed: 0, a: [0; 4], b: [0; 5], ca: [360, 317, -109, 98], cb: [0; 5] }
    }

    fn encode(&mut self, value: i32, other: i32, wide: bool) -> i32 {
        let current = value.wrapping_sub(self.output.wrapping_mul(31) >> 5);
        self.a = [self.last, self.last.wrapping_sub(self.a[0]), self.a[1], self.a[2]];
        let filtered = other.wrapping_sub(self.feed.wrapping_mul(31) >> 5);
        self.feed = other;
        self.b = [filtered, filtered.wrapping_sub(self.b[0]), self.b[1], self.b[2], self.b[3]];
        let input = if wide {
            let pa: i64 = self.a.iter().zip(&self.ca).map(|(&v, &c)| i64::from(v) * i64::from(c)).sum();
            let pb: i64 = self.b.iter().zip(&self.cb).map(|(&v, &c)| i64::from(v) * i64::from(c)).sum();
            (i64::from(current) - ((pa + (pb >> 1)) >> 10)) as i32
        } else {
            let pa = self.a.iter().zip(&self.ca).fold(0i32, |s, (&v, &c)| s.wrapping_add(v.wrapping_mul(c)));
            let pb = self.b.iter().zip(&self.cb).fold(0i32, |s, (&v, &c)| s.wrapping_add(v.wrapping_mul(c)));
            current.wrapping_sub(pa.wrapping_add(pb >> 1) >> 10)
        };
        self.last = current;
        self.output = value;
        let direction = sign(input);
        for (c, &v) in self.ca.iter_mut().zip(&self.a) {
            *c += sign(v) * direction;
        }
        for (c, &v) in self.cb.iter_mut().zip(&self.b) {
            *c += sign(v) * direction;
        }
        input
    }
}

#[derive(Debug, Clone)]
pub(super) struct TestApe {
    pub compression: u16,
    pub bits: u16,
    pub sample_rate: u32,
    pub blocks_per_frame: u32,
    /// Prédiction sur 64 bits (sinon arithmétique 32 bits modulaire).
    pub wide: bool,
}

/// Encode `planes` (un ou deux canaux) ; renvoie le fichier complet.
pub(super) fn encode_ape(options: &TestApe, planes: &[Vec<i32>]) -> Vec<u8> {
    let channels = planes.len();
    let total = planes[0].len();
    let per_frame = options.blocks_per_frame as usize;
    let frame_count = total.div_ceil(per_frame).max(1);
    let mut stream = Vec::new();
    let mut starts = Vec::new();
    for frame in 0..frame_count {
        starts.push(stream.len() as u32);
        let range = frame * per_frame..((frame + 1) * per_frame).min(total);
        let slices: Vec<Vec<i32>> = planes.iter().map(|plane| plane[range.clone()].to_vec()).collect();
        stream.extend(encode_frame(options, &slices));
    }
    stream.resize(stream.len().div_ceil(4) * 4, 0);
    let mut header = Vec::new();
    header.extend(options.compression.to_le_bytes());
    header.extend(0u16.to_le_bytes());
    header.extend(options.blocks_per_frame.to_le_bytes());
    header.extend(((total - (frame_count - 1) * per_frame) as u32).to_le_bytes());
    header.extend((frame_count as u32).to_le_bytes());
    header.extend(options.bits.to_le_bytes());
    header.extend((channels as u16).to_le_bytes());
    header.extend(options.sample_rate.to_le_bytes());
    let first = 52 + 24 + 4 * frame_count as u32;
    let table: Vec<u8> = starts.iter().flat_map(|start| (first + start).to_le_bytes()).collect();
    // Mots de 32 bits petit-boutistes : octets de chaque mot inversés.
    let data: Vec<u8> = stream.as_chunks::<4>().0.iter().flat_map(|&[a, b, c, d]| [d, c, b, a]).collect();
    let mut md5 = Md5::new();
    md5.update(&data);
    md5.update(&header);
    md5.update(&table);
    let mut file = Vec::new();
    file.extend(b"MAC ");
    file.extend(3990u16.to_le_bytes());
    file.extend(0u16.to_le_bytes());
    for value in [52u32, 24, table.len() as u32, 0, data.len() as u32, 0, 0] {
        file.extend(value.to_le_bytes());
    }
    file.extend(md5.finish());
    file.extend(&header);
    file.extend(&table);
    file.extend(&data);
    file
}

fn encode_frame(options: &TestApe, planes: &[Vec<i32>]) -> Vec<u8> {
    let count = planes[0].len();
    let silent = planes.iter().all(|plane| plane.iter().all(|&value| value == 0));
    let pseudo_stereo = planes.len() == 2 && planes[0] == planes[1];
    let flags = match (silent, planes.len(), pseudo_stereo) {
        (true, 1, _) => 1,
        (true, _, _) => 3,
        (false, 2, true) => 4,
        _ => 0,
    };
    let crc = crc_samples(u32::MAX, planes, count, usize::from(options.bits / 8));
    let mut stored = (!crc) >> 1;
    if flags != 0 {
        stored |= 0x8000_0000;
    }
    let mut frame = stored.to_be_bytes().to_vec();
    if flags != 0 {
        frame.extend((flags as u32).to_be_bytes());
    }
    // Le premier octet émis par le codeur (état initial, nul) est ignoré au décodage.
    let mut encoder = RangeEncoder::new();
    if !silent {
        let mut residuals: Vec<Vec<i32>> = if flags == 4 || planes.len() == 1 {
            vec![planes[0].clone()]
        } else {
            // Y = droite - gauche, X = gauche + Y / 2.
            let y: Vec<i32> = planes[0].iter().zip(&planes[1]).map(|(&l, &r)| r.wrapping_sub(l)).collect();
            let x: Vec<i32> = planes[0].iter().zip(&y).map(|(&l, &y)| l.wrapping_add(y / 2)).collect();
            vec![y, x]
        };
        let mut stages = [StageEncoder::new(); 2];
        if residuals.len() == 2 {
            let mut previous_x = 0;
            for index in 0..count {
                let y = residuals[0][index];
                let x = residuals[1][index];
                residuals[0][index] = stages[0].encode(y, previous_x, options.wide);
                residuals[1][index] = stages[1].encode(x, y, options.wide);
                previous_x = x;
            }
        } else {
            for value in residuals[0].iter_mut() {
                *value = stages[0].encode(*value, 0, options.wide);
            }
        }
        for plane in residuals.iter_mut() {
            for &(order, shift) in filter_levels(options.compression).iter().rev() {
                NnEncoder::new(order, shift).encode(plane);
            }
        }
        let mut rice = [ApeRice::new(); 2];
        for index in 0..count {
            for (channel, plane) in residuals.iter().enumerate() {
                encode_value(&mut encoder, &mut rice[channel], plane[index]);
            }
        }
    }
    frame.extend(encoder.finish());
    frame
}

/// Générateur pseudo-aléatoire reproductible (xorshift).
pub(super) struct TestRandom(pub u64);

impl TestRandom {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Signal musical approximatif : sinusoïdes, bruit et quelques sauts, à `bits` bits.
pub(super) fn test_signal(len: usize, bits: u16, seed: u64, level: f64) -> Vec<i32> {
    let mut random = TestRandom(seed | 1);
    let peak = ((1i64 << (bits - 1)) - 1) as f64;
    let mut phase = 0.0f64;
    (0..len)
        .map(|index| {
            phase += 0.031 + 0.0007 * (index as f64 / 997.0).sin();
            let noise = (random.next() % 2001) as f64 / 1000.0 - 1.0;
            let value = level * (0.6 * phase.sin() + 0.25 * (phase * 3.7).sin() + 0.15 * noise);
            let jump = if random.next().is_multiple_of(5000) { 0.5 } else { 0.0 };
            ((value + jump).clamp(-1.0, 1.0) * peak).round() as i32
        })
        .collect()
}
