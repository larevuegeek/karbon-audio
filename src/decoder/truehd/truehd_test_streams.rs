//! Écrivain de flux synthétiques : paramètres et résidus tirés au hasard dans tout ce que
//! le format permet, pour couvrir ce que les encodeurs disponibles n'emploient pas.

use super::truehd_bits::BitReader;
use super::{truehd_checks as checks, truehd_entropy as entropy};

/// Générateur xorshift, reproductible.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u32
    }

    /// De 0 à `limit` exclu.
    pub fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }

    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }
}

#[derive(Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    pub fn put(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> bit & 1) as u8) << (7 - self.bits % 8);
            self.bits += 1;
        }
    }

    fn append(&mut self, other: &Self) {
        for bit in 0..other.bits {
            self.put(u32::from(other.bytes[bit / 8] >> (7 - bit % 8) & 1), 1);
        }
    }

    fn align(&mut self) {
        self.put(0, (self.bits.next_multiple_of(16) - self.bits) as u32);
    }
}

/// Canaux et type d'un sous-flux.
#[derive(Clone, Copy)]
pub struct SubstreamShape {
    pub table_noise: bool,
    pub first: u32,
    pub coded: u32,
    pub channels: u32,
}

const fn shape(table_noise: bool, first: u32, coded: u32, channels: u32) -> SubstreamShape {
    SubstreamShape {
        table_noise,
        first,
        coded,
        channels,
    }
}

pub struct Shape {
    /// 0 à 2 : 48, 96, 192 kHz ; plus 8 : multiples de 44,1 kHz.
    pub rate_code: u32,
    /// `format_info` sans la fréquence.
    pub format: u32,
    pub substream_info: u32,
    pub substreams: &'static [SubstreamShape],
}

/// Contenus annoncés : ni matriçage Lt/Rt, ni Surround EX.
const MODIFIERS: u32 = 0b01 << 20 | 0b01 << 13;
const SURROUND_FORMAT: u32 = MODIFIERS | 0b0_1111 << 15 | 0b0_1111;
const FULL_FORMAT: u32 = MODIFIERS | 0b0_1111 << 15 | 0b100_1111;

/// Sous-flux des présentations à huit et à six canaux.
const fn presentations(eight: u32, six: u32) -> u32 {
    eight << 4 | six << 2
}

pub const STEREO: Shape = Shape {
    rate_code: 0,
    format: 0b01 << 22 | MODIFIERS | 1 << 15 | 1,
    substream_info: presentations(0b001, 0b01),
    substreams: &[shape(false, 0, 2, 2)],
};
pub const SURROUND: Shape = Shape {
    rate_code: 1,
    format: SURROUND_FORMAT,
    substream_info: presentations(0b011, 0b11),
    substreams: &[shape(false, 0, 2, 2), shape(true, 2, 6, 6)],
};
pub const FULL: Shape = Shape {
    rate_code: 0,
    format: FULL_FORMAT,
    substream_info: presentations(0b111, 0b11),
    substreams: &[
        shape(false, 0, 2, 2),
        shape(false, 2, 6, 6),
        shape(true, 6, 8, 8),
    ],
};
/// Chaque présentation est complète dans son propre sous-flux.
pub const INDEPENDENT: Shape = Shape {
    rate_code: 10,
    format: FULL_FORMAT,
    substream_info: presentations(0b100, 0b10),
    substreams: &[
        shape(false, 0, 2, 2),
        shape(true, 0, 6, 6),
        shape(true, 0, 8, 8),
    ],
};

/// Paramètres du canal dont dépend l'écriture des résidus.
#[derive(Clone, Copy)]
struct ChannelState {
    codebook: u8,
    low_bits: u32,
}

struct SubstreamState {
    shape: SubstreamShape,
    channels: [ChannelState; 8],
    quant_shifts: [u32; 8],
    low_bit_matrices: u32,
    block: u32,
    protected: bool,
}

/// `intervals` synchronisations majeures, suivies chacune de sept unités ordinaires.
pub fn stream(shape: &Shape, seed: u64, intervals: usize) -> Vec<u8> {
    altered_stream(shape, seed, intervals, |_, _| {}).concat()
}

/// De même, une unité par élément ; `alter` peut abîmer chaque segment avant le calcul des
/// sommes de contrôle, qui restent donc justes.
pub fn altered_stream(
    shape: &Shape,
    seed: u64,
    intervals: usize,
    mut alter: impl FnMut(&mut Random, &mut Vec<u8>),
) -> Vec<Vec<u8>> {
    let mut random = Random(seed | 1);
    let mut states: Vec<_> = shape
        .substreams
        .iter()
        .map(|&shape| SubstreamState {
            shape,
            channels: [ChannelState {
                codebook: 0,
                low_bits: 24,
            }; 8],
            quant_shifts: [0; 8],
            low_bit_matrices: 0,
            block: 8,
            protected: false,
        })
        .collect();
    let mut out = Vec::new();
    for index in 0..intervals * 8 {
        let mut segments: Vec<_> = states
            .iter_mut()
            .map(|state| state.segment(&mut random, 40 << (shape.rate_code & 7), index % 8 == 0))
            .collect();
        segments
            .iter_mut()
            .for_each(|segment| alter(&mut random, segment));
        out.push(unit(shape, index, index % 8 == 0, &segments));
    }
    out
}

/// Assemble une unité et calcule toutes ses sommes de contrôle.
pub fn unit(shape: &Shape, index: usize, major: bool, segments: &[Vec<u8>]) -> Vec<u8> {
    let mut sync = BitWriter::default();
    if major {
        sync.put(0xF872_6FBA, 32);
        sync.put(shape.rate_code << 28 | shape.format, 32);
        sync.put(0xB752, 16);
        sync.put(0, 32);
        sync.put(0x8800, 16);
        sync.put(segments.len() as u32, 4);
        sync.put(0, 4);
        sync.put(shape.substream_info, 8);
        sync.put(0, 32);
        sync.put(0, 32);
        sync.put(u32::from(checks::major_sync(&sync.bytes)), 16);
    }
    let mut directory = BitWriter::default();
    let mut end = 0;
    for segment in segments {
        end += segment.len() as u32 / 2 + 1;
        directory.put(if major { 0b0010 } else { 0b0110 }, 4);
        directory.put(end, 12);
    }
    let words = 2 + (sync.bytes.len() + directory.bytes.len()) as u32 / 2 + end;
    assert!(words < 1 << 12);
    let mut head = BitWriter::default();
    head.put(words, 16);
    head.put((index * 40) as u32 & 0xFFFF, 16);
    let check = 0xF ^ checks::nibbles(&head.bytes) ^ checks::nibbles(&directory.bytes);
    head.bytes[0] |= check << 4;

    let mut unit = head.bytes;
    unit.extend(sync.bytes);
    unit.extend(directory.bytes);
    for segment in segments {
        let (parity, crc) = checks::substream(segment);
        unit.extend(segment);
        unit.extend([parity, crc]);
    }
    unit
}

impl SubstreamState {
    fn segment(&mut self, random: &mut Random, frames: u32, major: bool) -> Vec<u8> {
        let mut bits = BitWriter::default();
        let blocks = if self.shape.table_noise {
            1 + random.below(2)
        } else {
            1 + random.below(4)
        };
        // Comme les encodeurs réels : matrices et décalages au premier bloc seulement ; filtres
        // dans un seul bloc, jamais celui d'un redémarrage, qui n'a pas de passé.
        let filtered = random.below(blocks);
        let mut left = frames;
        for block in 0..blocks {
            let size = if block + 1 == blocks {
                left
            } else {
                8 + random.below(left - 8 * (blocks - block) + 1)
            };
            left -= size;
            let restarts = major && block == 0;
            let has_header =
                restarts || size != self.block || block == filtered || random.chance(30);
            bits.put(has_header.into(), 1);
            if has_header {
                bits.put(restarts.into(), 1);
                if restarts {
                    self.restart_header(&mut bits, random);
                }
                let filters = block == filtered && !restarts;
                self.block_header(&mut bits, random, size, block == 0, filters);
            }
            let mut data = BitWriter::default();
            self.residuals(&mut data, random);
            if self.protected {
                bits.put(data.bits as u32 + 16, 16);
                data.put(0, 8);
            }
            bits.append(&data);
            bits.put((block + 1 == blocks).into(), 1);
        }
        bits.align();
        bits.bytes
    }

    fn restart_header(&mut self, bits: &mut BitWriter, random: &mut Random) {
        let shape = self.shape;
        let mut header = BitWriter::default();
        header.put(if shape.table_noise { 0x31EB } else { 0x31EA }, 14);
        header.put(0, 16);
        header.put(shape.first, 4);
        header.put(shape.coded - 1, 4);
        header.put(shape.channels - 1, 4);
        header.put(random.below(6), 4);
        header.put(random.below(1 << 23), 23);
        header.put(0, 4);
        header.put(24, 5);
        header.put(24, 5);
        header.put(24, 5);
        self.protected = random.chance(30);
        header.put(self.protected.into(), 1);
        header.put(0, 8 + 16);
        for channel in 0..shape.channels {
            header.put(channel, 6);
        }
        let crc = checks::restart_header(BitReader::new(&header.bytes), header.bits);
        header.put(crc.into(), 8);
        bits.append(&header);
        self.channels = [ChannelState {
            codebook: 0,
            low_bits: 24,
        }; 8];
        self.quant_shifts = [0; 8];
        self.low_bit_matrices = 0;
        self.block = 8;
    }

    fn block_header(
        &mut self,
        bits: &mut BitWriter,
        random: &mut Random,
        size: u32,
        first: bool,
        filtered: bool,
    ) {
        // Champs permis : tous, redits de temps en temps.
        let announces = random.chance(20);
        bits.put(announces.into(), 1);
        if announces {
            bits.put(0xFF, 8);
        }
        bits.put((size != self.block).into(), 1);
        if size != self.block {
            bits.put(size, 9);
            self.block = size;
        }
        let matrices = first && random.chance(60);
        bits.put(matrices.into(), 1);
        if matrices {
            self.matrices(bits, random);
        }
        let shifts = first && random.chance(30);
        bits.put(shifts.into(), 1);
        if shifts {
            (0..self.shape.channels).for_each(|_| bits.put(random.below(3), 4));
        }
        let quant = first && random.chance(30);
        bits.put(quant.into(), 1);
        if quant {
            for shift in &mut self.quant_shifts[..self.shape.coded as usize] {
                *shift = random.below(5);
                bits.put(*shift, 4);
            }
        }
        for channel in self.shape.first..self.shape.coded {
            let state = &mut self.channels[channel as usize];
            // Les 24 bits par défaut d'un redémarrage déborderaient : toujours remplacés.
            let present = state.low_bits == 24 || random.chance(60);
            bits.put(present.into(), 1);
            if !present {
                continue;
            }
            let filters = filtered && random.chance(80);
            bits.put(filters.into(), 1);
            bits.put_filters(random, filters);
            let offset = random.chance(40);
            bits.put(offset.into(), 1);
            if offset {
                bits.put(random.below(1 << 15), 15);
            }
            *state = ChannelState {
                codebook: random.below(4) as u8,
                // Jamais sous le plus grand pas de quantification.
                low_bits: 4 + random.below(11),
            };
            bits.put(state.codebook.into(), 2);
            bits.put(state.low_bits, 5);
        }
    }

    fn matrices(&mut self, bits: &mut BitWriter, random: &mut Random) {
        let count = random.below(7);
        let sources = self.shape.channels + if self.shape.table_noise { 0 } else { 2 };
        self.low_bit_matrices = 0;
        bits.put(count, 4);
        for index in 0..count {
            bits.put(random.below(self.shape.channels), 4);
            let fraction = random.below(15);
            bits.put(fraction, 4);
            let low_bits = random.chance(50);
            bits.put(low_bits.into(), 1);
            self.low_bit_matrices |= u32::from(low_bits) << index;
            for _ in 0..sources {
                let present = random.chance(60);
                bits.put(present.into(), 1);
                if present {
                    bits.put(random.below(1 << (fraction + 2)), fraction + 2);
                }
            }
            if self.shape.table_noise {
                bits.put(random.below(9), 4);
            }
        }
    }

    fn residuals(&self, bits: &mut BitWriter, random: &mut Random) {
        for _ in 0..self.block {
            for _ in 0..self.low_bit_matrices.count_ones() {
                bits.put(random.below(2), 1);
            }
            for channel in self.shape.first..self.shape.coded {
                let state = self.channels[channel as usize];
                loop {
                    let window = random.below(512);
                    let codebook = entropy::codebook(state.codebook);
                    let code = entropy::lookup(codebook, u64::from(window) << 55);
                    if code.is_valid() {
                        bits.put(window >> (9 - code.length), code.length.into());
                        break;
                    }
                }
                let low = state.low_bits - self.quant_shifts[channel as usize];
                bits.put(random.below(1 << low), low);
            }
        }
    }
}

impl BitWriter {
    /// Les deux filtres, FIR annoncé par l'appelant ; coefficients assez petits pour que la
    /// prédiction reste stable.
    fn put_filters(&mut self, random: &mut Random, fir: bool) {
        let shift = 10 + random.below(6);
        let mut order = 0;
        if fir {
            order = random.below(9);
            self.put_filter(random, order, shift);
            if order != 0 {
                self.put(0, 1);
            }
        }
        // L'échelle est commune : pas d'IIR sans FIR redéfini.
        self.put(fir.into(), 1);
        if fir {
            let order = random.below(5.min(9 - order));
            self.put_filter(random, order, shift);
            if order != 0 {
                let history = random.chance(50);
                self.put(history.into(), 1);
                if history {
                    let size = random.below(16);
                    self.put(size, 4);
                    self.put(random.below(6), 4);
                    (0..order).for_each(|_| self.put(random.below(1 << size), size));
                }
            }
        }
    }

    fn put_filter(&mut self, random: &mut Random, order: u32, shift: u32) {
        self.put(order, 4);
        if order == 0 {
            return;
        }
        self.put(shift, 4);
        // Au plus 2^(shift-4) par coefficient : douze au plus restent sous l'unité.
        let scale = random.below(3);
        let size = shift - 3 - scale;
        self.put(size, 5);
        self.put(scale, 3);
        (0..order).for_each(|_| self.put(random.below(1 << size), size));
    }
}

/// Une matrice nulle dont le bruit sort tel quel : relève la table de bruit d'un décodeur.
/// Une unité par graine de `seeds`.
pub fn noise_probe(seeds: impl Iterator<Item = u32>) -> Vec<u8> {
    const SUBSTREAMS: &[SubstreamShape] = &[shape(true, 0, 2, 2)];
    let shape = Shape {
        substreams: SUBSTREAMS,
        ..STEREO
    };
    let mut out = Vec::new();
    for (index, seed) in seeds.enumerate() {
        let mut bits = BitWriter::default();
        let mut header = BitWriter::default();
        header.put(0x31EB, 14);
        header.put(0, 16);
        header.put(0, 4);
        header.put(1, 4);
        header.put(1, 4);
        header.put(0, 4);
        header.put(seed, 23);
        header.put(0, 4);
        header.put(0x6318, 15);
        header.put(0, 25);
        header.put(1, 12);
        let crc = checks::restart_header(BitReader::new(&header.bytes), header.bits);
        header.put(crc.into(), 8);
        bits.put(0b11, 2);
        bits.append(&header);
        bits.put(0b01, 2); // Taille de bloc : 40.
        bits.put(40, 9);
        bits.put(0b1000_1000_0000_0000, 16); // Une matrice nulle vers le canal 0…
        bits.put(7, 4); // … et le bruit à l'échelle 1.
        bits.put(0, 2);
        for _ in 0..2 {
            bits.put(0b10_0000, 6);
            bits.put(0, 5);
        }
        bits.put(1, 1);
        bits.align();
        out.extend(unit(&shape, index, true, &[bits.bytes]));
    }
    out
}
