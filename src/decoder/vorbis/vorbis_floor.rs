//! Planchers Vorbis (sections 6 et 7) : type 0 (LSP) et type 1 (segments par morceaux).
//! Une fin de paquet pendant la lecture rend le plancher inutilisé (canal silencieux).

use super::vorbis_bit_reader::VorbisBitReader;
use super::vorbis_codebook::{VorbisCodebook, ilog};
use crate::decoder::invalid_data;
use std::f32::consts::PI;
use std::io;

const FLOOR1_MAX_VALUES: usize = 65;

pub(crate) enum VorbisFloor {
    Zero(Floor0),
    One(Floor1),
}

pub(crate) struct Floor0 {
    order: usize,
    bark_map_size: u16,
    amplitude_bits: u32,
    amplitude_offset: u32,
    books: Vec<u8>,
    short_exponent: u8,
    map_short: Vec<i32>,
    map_long: Vec<i32>,
}

#[derive(Default, Clone, Copy)]
struct Floor1Class {
    dimensions: usize,
    subclass_bits: u32,
    master_book: usize,
    /// Livre de chaque sous-classe, `None` pour une valeur nulle.
    sub_books: [Option<u8>; 8],
}

pub(crate) struct Floor1 {
    partition_classes: Vec<u8>,
    classes: [Floor1Class; 16],
    multiplier: i32,
    x_list: Vec<u32>,
    /// Indices de `x_list` dans l'ordre croissant des abscisses.
    sorted: Vec<u8>,
    /// Voisins bas et haut de chaque point (section 9.2.4 et 9.2.5).
    neighbors: Vec<(u8, u8)>,
}

/// Fin de paquet : plancher inutilisé ; autre erreur : paquet indécodable.
macro_rules! or_unused {
    ($expression:expr) => {
        match $expression {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(error) => return Err(error),
        }
    };
}

impl VorbisFloor {
    pub(crate) fn read(
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        short_exponent: u8,
        long_exponent: u8,
    ) -> io::Result<Self> {
        match reader.read(16)? {
            0 => Ok(Self::Zero(Floor0::read(
                reader,
                codebooks,
                short_exponent,
                long_exponent,
            )?)),
            1 => Ok(Self::One(Floor1::read(reader, codebooks)?)),
            _ => Err(invalid_data("Type de plancher Vorbis invalide")),
        }
    }

    /// Lit le plancher d'un canal et calcule sa courbe sur `output` (n/2 valeurs).
    /// Renvoie `false` si le plancher est inutilisé.
    pub(crate) fn decode(
        &self,
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        exponent: u8,
        output: &mut [f32],
    ) -> io::Result<bool> {
        match self {
            Self::Zero(floor) => floor.decode(reader, codebooks, exponent, output),
            Self::One(floor) => floor.decode(reader, codebooks, output),
        }
    }
}

fn bark(x: f64) -> f64 {
    13.1 * (0.00074 * x).atan() + 2.24 * (0.000_000_018_5 * x * x).atan() + 0.0001 * x
}

fn bark_map(n: usize, rate: u16, size: u16) -> Vec<i32> {
    let rate = f64::from(rate);
    let scale = f64::from(size) / bark(0.5 * rate);
    (0..n)
        .map(|index| {
            let value = (bark(rate * index as f64 / (2.0 * n as f64)) * scale).floor() as i32;
            value.min(i32::from(size) - 1)
        })
        .collect()
}

impl Floor0 {
    fn read(
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        short_exponent: u8,
        long_exponent: u8,
    ) -> io::Result<Self> {
        let order = reader.read(8)? as usize;
        let rate = reader.read(16)? as u16;
        let bark_map_size = reader.read(16)? as u16;
        let amplitude_bits = reader.read(6)?;
        let amplitude_offset = reader.read(8)?;
        let count = reader.read(4)? as usize + 1;
        let mut books = Vec::with_capacity(count);
        for _ in 0..count {
            let book = reader.read(8)?;
            if book as usize >= codebooks.len() {
                return Err(invalid_data("Livre de plancher Vorbis invalide"));
            }
            books.push(book as u8);
        }
        if rate == 0 || bark_map_size == 0 {
            return Err(invalid_data("Plancher Vorbis de type 0 invalide"));
        }
        Ok(Self {
            order,
            bark_map_size,
            amplitude_bits,
            amplitude_offset,
            books,
            short_exponent,
            map_short: bark_map(1 << (short_exponent - 1), rate, bark_map_size),
            map_long: bark_map(1 << (long_exponent - 1), rate, bark_map_size),
        })
    }

    fn decode(
        &self,
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        exponent: u8,
        output: &mut [f32],
    ) -> io::Result<bool> {
        // Amplitude sur 63 bits au plus : lue en deux fois.
        let low_bits = self.amplitude_bits.min(32);
        let mut amplitude = u64::from(or_unused!(reader.read(low_bits)));
        if self.amplitude_bits > 32 {
            amplitude |= u64::from(or_unused!(reader.read(self.amplitude_bits - 32))) << 32;
        }
        if amplitude == 0 {
            return Ok(false);
        }
        let book_index = or_unused!(reader.read(ilog(self.books.len() as u32))) as usize;
        let Some(&book) = self.books.get(book_index) else {
            return Err(invalid_data("Livre de plancher Vorbis invalide"));
        };
        let codebook = &codebooks[usize::from(book)];
        let mut coefficients = [0f32; 256];
        let mut index = 0;
        let mut last = 0.0;
        while index < self.order {
            let vector = or_unused!(codebook.decode_vector(reader));
            let count = vector.len().min(self.order - index);
            if count == 0 {
                break;
            }
            for (coefficient, &value) in coefficients[index..index + count].iter_mut().zip(vector) {
                *coefficient = last + value;
            }
            index += count;
            last = coefficients[index - 1];
        }
        for coefficient in &mut coefficients[..self.order] {
            *coefficient = 2.0 * coefficient.cos();
        }

        let n = output.len();
        let map = if exponent == self.short_exponent {
            &self.map_short
        } else {
            &self.map_long
        };
        let step = PI / f32::from(self.bark_map_size);
        let scale = ((1u64 << self.amplitude_bits) - 1) as f32;
        let amplitude_offset = self.amplitude_offset as f32;
        let numerator = amplitude.wrapping_mul(u64::from(self.amplitude_offset)) as f32;
        let mut index = 0;
        while index < n {
            let condition = map[index];
            let cos_omega = (step * condition as f32).cos();
            let two_cos = 2.0 * cos_omega;
            let mut p = 1.0f32;
            let mut q = 1.0f32;
            let mut pairs = coefficients[..self.order].chunks_exact(2);
            for pair in &mut pairs {
                p *= pair[1] - two_cos;
                q *= pair[0] - two_cos;
            }
            if let [last] = pairs.remainder() {
                q *= last - two_cos;
                p = p * p * (1.0 - cos_omega * cos_omega);
                q = q * q * 0.25;
            } else {
                p = p * p * ((1.0 - cos_omega) / 2.0);
                q = q * q * ((1.0 + cos_omega) / 2.0);
            }
            if p + q == 0.0 {
                return Err(invalid_data("Coefficients de plancher Vorbis invalides"));
            }
            let value = (0.115_129_25 * (numerator / ((p + q).sqrt() * scale) - amplitude_offset)).exp();
            while index < n && map[index] == condition {
                output[index] = value;
                index += 1;
            }
        }
        Ok(true)
    }
}

impl Floor1 {
    fn read(reader: &mut VorbisBitReader<'_>, codebooks: &[VorbisCodebook]) -> io::Result<Self> {
        let partitions = reader.read(5)? as usize;
        let mut partition_classes = Vec::with_capacity(partitions);
        for _ in 0..partitions {
            partition_classes.push(reader.read(4)? as u8);
        }
        let class_count = partition_classes
            .iter()
            .max()
            .map_or(0, |&class| usize::from(class) + 1);
        let mut classes = [Floor1Class::default(); 16];
        let check = |book: u32| {
            if book as usize >= codebooks.len() {
                Err(invalid_data("Livre de plancher Vorbis invalide"))
            } else {
                Ok(book as usize)
            }
        };
        for class in &mut classes[..class_count] {
            class.dimensions = reader.read(3)? as usize + 1;
            class.subclass_bits = reader.read(2)?;
            if class.subclass_bits != 0 {
                class.master_book = check(reader.read(8)?)?;
            }
            for book in &mut class.sub_books[..1 << class.subclass_bits] {
                let value = reader.read(8)?;
                if value > 0 {
                    *book = Some(check(value - 1)? as u8);
                }
            }
        }
        let multiplier = reader.read(2)? as i32 + 1;
        let range_bits = reader.read(4)?;
        let mut x_list = vec![0, 1 << range_bits];
        for &class in &partition_classes {
            let dimensions = classes[usize::from(class)].dimensions;
            if x_list.len() + dimensions > FLOOR1_MAX_VALUES {
                return Err(invalid_data("Plancher Vorbis de type 1 trop grand"));
            }
            for _ in 0..dimensions {
                let x = reader.read(range_bits)?;
                if x_list.contains(&x) {
                    return Err(invalid_data("Abscisses de plancher Vorbis en double"));
                }
                x_list.push(x);
            }
        }
        let mut sorted: Vec<u8> = (0..x_list.len() as u8).collect();
        sorted.sort_by_key(|&index| x_list[usize::from(index)]);
        let neighbors = (0..x_list.len())
            .map(|index| {
                let x = x_list[index];
                let mut low = (0u8, None::<u32>);
                let mut high = (0u8, None::<u32>);
                for (candidate, &value) in x_list[..index].iter().enumerate() {
                    if value < x && low.1.is_none_or(|best| value > best) {
                        low = (candidate as u8, Some(value));
                    }
                    if value > x && high.1.is_none_or(|best| value < best) {
                        high = (candidate as u8, Some(value));
                    }
                }
                (low.0, high.0)
            })
            .collect();
        Ok(Self {
            partition_classes,
            classes,
            multiplier,
            x_list,
            sorted,
            neighbors,
        })
    }

    fn range(&self) -> i32 {
        [256, 128, 86, 64][(self.multiplier - 1) as usize]
    }

    fn decode(
        &self,
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        output: &mut [f32],
    ) -> io::Result<bool> {
        if !or_unused!(reader.read_bool()) {
            return Ok(false);
        }
        let range = self.range();
        let range_bits = ilog(range as u32 - 1);
        let mut y = [0i32; FLOOR1_MAX_VALUES];
        y[0] = or_unused!(reader.read(range_bits)) as i32;
        y[1] = or_unused!(reader.read(range_bits)) as i32;
        let mut offset = 2;
        for &class in &self.partition_classes {
            let class = &self.classes[usize::from(class)];
            let sub_mask = (1u32 << class.subclass_bits) - 1;
            let mut value = 0;
            if class.subclass_bits > 0 {
                value = or_unused!(codebooks[class.master_book].decode(reader));
            }
            for slot in &mut y[offset..offset + class.dimensions] {
                let book = class.sub_books[(value & sub_mask) as usize];
                value >>= class.subclass_bits;
                *slot = match book {
                    Some(book) => or_unused!(codebooks[usize::from(book)].decode(reader)) as i32,
                    None => 0,
                };
            }
            offset += class.dimensions;
        }
        self.synthesize(&y, range, output);
        Ok(true)
    }

    fn synthesize(&self, y: &[i32; FLOOR1_MAX_VALUES], range: i32, output: &mut [f32]) {
        // Étape 1 : amplitudes des points (section 7.2.4).
        let count = self.x_list.len();
        let mut final_y = [0i32; FLOOR1_MAX_VALUES];
        let mut used = [false; FLOOR1_MAX_VALUES];
        final_y[0] = y[0];
        final_y[1] = y[1];
        used[0] = true;
        used[1] = true;
        for index in 2..count {
            let (low, high) = self.neighbors[index];
            let (low, high) = (usize::from(low), usize::from(high));
            let predicted = render_point(
                self.x_list[low],
                final_y[low],
                self.x_list[high],
                final_y[high],
                self.x_list[index],
            );
            let value = y[index];
            let high_room = range - predicted;
            let low_room = predicted;
            if value == 0 {
                used[index] = false;
                final_y[index] = predicted;
                continue;
            }
            let room = 2 * high_room.min(low_room);
            used[low] = true;
            used[high] = true;
            used[index] = true;
            final_y[index] = if value >= room {
                if high_room > low_room {
                    value - low_room + predicted
                } else {
                    predicted - value + high_room - 1
                }
            } else if value & 1 == 1 {
                predicted - (value + 1) / 2
            } else {
                predicted + value / 2
            };
        }

        // Étape 2 : segments entre les points utilisés, dans l'ordre des abscisses.
        let n = output.len() as u32;
        let first = usize::from(self.sorted[0]);
        let mut low_x = 0;
        let mut low_y = (final_y[first] * self.multiplier).clamp(0, 255);
        let mut high_x = 0;
        let mut high_y = 0;
        for &index in &self.sorted[1..] {
            let index = usize::from(index);
            if used[index] {
                high_y = (final_y[index] * self.multiplier).clamp(0, 255);
                high_x = self.x_list[index];
                render_line(low_x, low_y, high_x, high_y, output);
                low_x = high_x;
                low_y = high_y;
            }
        }
        if high_x < n {
            render_line(high_x, high_y, n, high_y, output);
        }
    }
}

fn render_point(x0: u32, y0: i32, x1: u32, y1: i32, x: u32) -> i32 {
    let dy = y1.wrapping_sub(y0);
    let adx = x1.wrapping_sub(x0);
    if adx == 0 {
        return y0;
    }
    let span = x.wrapping_sub(x0);
    // Division 32 bits quand le produit tient (toujours pour un flux valide).
    let offset = match dy.unsigned_abs().checked_mul(span) {
        Some(product) => i64::from(product / adx),
        None => (u64::from(dy.unsigned_abs()) * u64::from(span) / u64::from(adx)) as i64,
    };
    (if dy < 0 {
        i64::from(y0) - offset
    } else {
        i64::from(y0) + offset
    }) as i32
}

/// Segment de `x0` (inclus) à `x1` (exclu), borné à la longueur de `output`.
/// Le tracé entier de la spécification vaut y0 ± ⌊k·|dy| / dx⌋ au k-ième point : une pente
/// douce se rend par paliers constants, une pente raide pas à pas.
fn render_line(x0: u32, y0: i32, x1: u32, y1: i32, output: &mut [f32]) {
    let n = output.len();
    let start = x0 as usize;
    if start >= n || x1 <= x0 {
        return;
    }
    let output = &mut output[start..(x1 as usize).min(n)];
    let dy = y1 - y0;
    let adx = (x1 - x0) as i32;
    let ady = dy.abs();
    let sign = if dy < 0 { -1 } else { 1 };
    if 4 * ady < adx {
        let count = output.len() as i64;
        let (adx, ady) = (i64::from(adx), i64::from(ady));
        let mut k = 0i64;
        let mut level = 0i64;
        while k < count {
            // Le palier `level` dure tant que k·|dy| < (level + 1)·dx.
            let next = if ady == 0 {
                count
            } else {
                (((level + 1) * adx + ady - 1) / ady).min(count)
            };
            let value = INVERSE_DB[((y0 + sign * level as i32) & 255) as usize];
            output[k as usize..next as usize].fill(value);
            k = next;
            level += 1;
        }
        return;
    }
    let base = dy / adx;
    let step = if dy < 0 { base - 1 } else { base + 1 };
    let ady = ady - base.abs() * adx;
    let mut y = y0;
    let mut error = 0;
    // Les valeurs restent entre y0 et y1 (0 à 255) : le masque n'écarte que des données invalides.
    output[0] = INVERSE_DB[(y & 255) as usize];
    // Sans branche : les retenues du tracé sont irrégulières, donc mal prédites.
    for value in &mut output[1..] {
        error += ady;
        let carry = i32::from(error >= adx);
        error -= carry * adx;
        y += base + carry * (step - base);
        *value = INVERSE_DB[(y & 255) as usize];
    }
}

/// Table de conversion décibels → amplitude linéaire (section 10.1).
#[rustfmt::skip]
static INVERSE_DB: [f32; 256] = [
    1.0649863e-07, 1.1341951e-07, 1.2079015e-07, 1.2863978e-07,
    1.3699951e-07, 1.4590251e-07, 1.5538408e-07, 1.6548181e-07,
    1.7623575e-07, 1.8768855e-07, 1.9988561e-07, 2.1287530e-07,
    2.2670913e-07, 2.4144197e-07, 2.5713223e-07, 2.7384213e-07,
    2.9163793e-07, 3.1059021e-07, 3.3077411e-07, 3.5226968e-07,
    3.7516214e-07, 3.9954229e-07, 4.2550680e-07, 4.5315863e-07,
    4.8260743e-07, 5.1396998e-07, 5.4737065e-07, 5.8294187e-07,
    6.2082472e-07, 6.6116941e-07, 7.0413592e-07, 7.4989464e-07,
    7.9862701e-07, 8.5052630e-07, 9.0579828e-07, 9.6466216e-07,
    1.0273513e-06, 1.0941144e-06, 1.1652161e-06, 1.2409384e-06,
    1.3215816e-06, 1.4074654e-06, 1.4989305e-06, 1.5963394e-06,
    1.7000785e-06, 1.8105592e-06, 1.9282195e-06, 2.0535261e-06,
    2.1869758e-06, 2.3290978e-06, 2.4804557e-06, 2.6416497e-06,
    2.8133190e-06, 2.9961443e-06, 3.1908506e-06, 3.3982101e-06,
    3.6190449e-06, 3.8542308e-06, 4.1047004e-06, 4.3714470e-06,
    4.6555282e-06, 4.9580707e-06, 5.2802740e-06, 5.6234160e-06,
    5.9888572e-06, 6.3780469e-06, 6.7925283e-06, 7.2339451e-06,
    7.7040476e-06, 8.2047000e-06, 8.7378876e-06, 9.3057248e-06,
    9.9104632e-06, 1.0554501e-05, 1.1240392e-05, 1.1970856e-05,
    1.2748789e-05, 1.3577278e-05, 1.4459606e-05, 1.5399272e-05,
    1.6400004e-05, 1.7465768e-05, 1.8600792e-05, 1.9809576e-05,
    2.1096914e-05, 2.2467911e-05, 2.3928002e-05, 2.5482978e-05,
    2.7139006e-05, 2.8902651e-05, 3.0780908e-05, 3.2781225e-05,
    3.4911534e-05, 3.7180282e-05, 3.9596466e-05, 4.2169667e-05,
    4.4910090e-05, 4.7828601e-05, 5.0936773e-05, 5.4246931e-05,
    5.7772202e-05, 6.1526565e-05, 6.5524908e-05, 6.9783085e-05,
    7.4317983e-05, 7.9147585e-05, 8.4291040e-05, 8.9768747e-05,
    9.5602426e-05, 0.00010181521, 0.00010843174, 0.00011547824,
    0.00012298267, 0.00013097477, 0.00013948625, 0.00014855085,
    0.00015820453, 0.00016848555, 0.00017943469, 0.00019109536,
    0.00020351382, 0.00021673929, 0.00023082423, 0.00024582449,
    0.00026179955, 0.00027881276, 0.00029693158, 0.00031622787,
    0.00033677814, 0.00035866388, 0.00038197188, 0.00040679456,
    0.00043323036, 0.00046138411, 0.00049136745, 0.00052329927,
    0.00055730621, 0.00059352311, 0.00063209358, 0.00067317058,
    0.00071691700, 0.00076350630, 0.00081312324, 0.00086596457,
    0.00092223983, 0.00098217216, 0.0010459992,  0.0011139742,
    0.0011863665,  0.0012634633,  0.0013455702,  0.0014330129,
    0.0015261382,  0.0016253153,  0.0017309374,  0.0018434235,
    0.0019632195,  0.0020908006,  0.0022266726,  0.0023713743,
    0.0025254795,  0.0026895994,  0.0028643847,  0.0030505286,
    0.0032487691,  0.0034598925,  0.0036847358,  0.0039241906,
    0.0041792066,  0.0044507950,  0.0047400328,  0.0050480668,
    0.0053761186,  0.0057254891,  0.0060975636,  0.0064938176,
    0.0069158225,  0.0073652516,  0.0078438871,  0.0083536271,
    0.0088964928,  0.009474637,   0.010090352,   0.010746080,
    0.011444421,   0.012188144,   0.012980198,   0.013823725,
    0.014722068,   0.015678791,   0.016697687,   0.017782797,
    0.018938423,   0.020169149,   0.021479854,   0.022875735,
    0.024362330,   0.025945531,   0.027631618,   0.029427276,
    0.031339626,   0.033376252,   0.035545228,   0.037855157,
    0.040315199,   0.042935108,   0.045725273,   0.048696758,
    0.051861348,   0.055231591,   0.058820850,   0.062643361,
    0.066714279,   0.071049749,   0.075666962,   0.080584227,
    0.085821044,   0.091398179,   0.097337747,   0.10366330,
    0.11039993,    0.11757434,    0.12521498,    0.13335215,
    0.14201813,    0.15124727,    0.16107617,    0.17154380,
    0.18269168,    0.19456402,    0.20720788,    0.22067342,
    0.23501402,    0.25028656,    0.26655159,    0.28387361,
    0.30232132,    0.32196786,    0.34289114,    0.36517414,
    0.38890521,    0.41417847,    0.44109412,    0.46975890,
    0.50028648,    0.53279791,    0.56742212,    0.60429640,
    0.64356699,    0.68538959,    0.72993007,    0.77736504,
    0.82788260,    0.88168307,    0.9389798,     1.0,
];
