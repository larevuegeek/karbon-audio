//! Bancs de synthèse en virgule fixe (32 et 64 bandes) et interpolation entière du LFE : la
//! sortie du Core à laquelle l'XLL ajoute son résidu doit être reproduite au bit près, comme
//! le fait le décodeur de référence en arithmétique entière.
//!
//! Chaque instant : une DCT-IV entière (¼·DCT-IV sur 32 points, ¼√2·DCT-IV sur 64) donne
//! Y[i] = X[i] − X[N−1−i] et Y[N/2+i] = X[i] + X[N−1−i] ; Y est rangé dans un historique
//! circulaire de 512 (1024) valeurs. La DCT est factorisée en sommes de paires, DCT 8 points
//! directes, puis modulations par 1/(2cos) ; chaque étage est borné à 24 bits signés et les
//! produits arrondis au plus proche (Q23). Une entrée trop forte (somme des modules au-delà de
//! 2^22) est divisée par 4 avant la DCT et remultipliée après. La fenêtre (tables entières
//! `dts_qmf_fixed_tables`) accumule sur 64 bits : la moitié de chaque somme est rendue tout de
//! suite, l'autre, arrondie à l'entier, est reprise à l'instant suivant.

use super::dts_qmf_fixed_tables::{
    LFE_FIR_64_FIXED, QMF32_NONPERFECT_FIXED, QMF32_PERFECT_FIXED, QMF64_FIXED,
};
use std::sync::LazyLock;

#[inline(always)]
pub(super) fn clip23(value: i64) -> i32 {
    value.clamp(-(1 << 23), (1 << 23) - 1) as i32
}

/// `value / 2^bits` arrondi au plus proche, résultat tronqué à 32 bits comme en C.
#[inline(always)]
pub(super) fn norm(value: i64, bits: u32) -> i32 {
    ((value + (1 << (bits - 1))) >> bits) as i32
}

#[inline(always)]
fn mul23(a: i32, b: i32) -> i32 {
    norm(i64::from(a) * i64::from(b), 23)
}

/// Coefficients des étages de la DCT entière, Q23 arrondis au plus proche.
struct DctTables {
    /// DCT 8 points : cos((2i+1)(2j+1)π/32).
    dct_a: [[i32; 8]; 8],
    /// DCT 8 points sur entrées sommées : cos((2i+1)(j+1)π/16), j < 7.
    dct_b: [[i32; 7]; 8],
    /// ±1/(2cos((2i+1)π/64)), négatif pour i ≥ 8.
    mod_a: [i32; 16],
    /// 1/(2cos((2i+1)π/32)).
    mod_b: [i32; 8],
    /// ±1/(8cos((2i+1)π/128)), négatif pour i ≥ 16.
    mod_c: [i32; 32],
    /// ±1/(2cos((2i+1)π/128)), négatif pour i ≥ 16.
    mod64_a: [i32; 32],
    /// 1/(2cos((2i+1)π/64)).
    mod64_b: [i32; 16],
    /// ±1/(8√2·cos((2i+1)π/256)), négatif pour i ≥ 32.
    mod64_c: [i32; 64],
}

/// Coefficients du décodeur de référence qui s'écartent d'une unité ou deux de l'arrondi du
/// calcul en double précision (tous au-delà de 1,0 en Q23) : retrouvés en ajustant la sortie
/// entière sur celle de FFmpeg (`-flags bitexact`), au bit près sur les flux d'essai.
const MOD_A_OVERRIDES: [(usize, i32); 4] = [
    (11, -9_809_974),
    (12, -12_450_076),
    (13, -17_261_920),
    (14, -28_585_092),
];
const MOD_B_OVERRIDES: [(usize, i32); 1] = [(5, 8_897_610)];
const MOD_C_OVERRIDES: [(usize, i32); 2] = [(30, -14_253_820), (31, -42_727_120)];
const MOD64_A_OVERRIDES: [(usize, i32); 8] = [
    (21, -8_509_474),
    (22, -9_328_732),
    (23, -10_350_140),
    (25, -13_371_208),
    (27, -19_143_224),
    (28, -24_533_560),
    (29, -34_264_200),
    (30, -57_015_280),
];
/// Mêmes valeurs que les modules de `MOD_A_OVERRIDES`.
const MOD64_B_OVERRIDES: [(usize, i32); 4] = [
    (11, 9_809_974),
    (12, 12_450_076),
    (13, 17_261_920),
    (14, 28_585_092),
];
const MOD64_C_OVERRIDES: [(usize, i32); 2] = [(61, -12_091_426), (62, -20_144_284)];

fn overridden<const N: usize>(mut table: [i32; N], overrides: &[(usize, i32)]) -> [i32; N] {
    for &(index, value) in overrides {
        table[index] = value;
    }
    table
}

static TABLES: LazyLock<DctTables> = LazyLock::new(|| {
    use std::f64::consts::PI;
    let q23 = |value: f64| (value * f64::from(1 << 23)).round() as i32;
    let modulation = |count: usize, scale: f64, divisor: f64, index: usize| {
        let sign = if index < count / 2 { 1.0 } else { -1.0 };
        q23(sign * scale / ((2 * index + 1) as f64 * PI / divisor).cos())
    };
    DctTables {
        dct_a: std::array::from_fn(|i| {
            std::array::from_fn(|j| q23((((2 * i + 1) * (2 * j + 1)) as f64 * PI / 32.0).cos()))
        }),
        dct_b: std::array::from_fn(|i| {
            std::array::from_fn(|j| q23((((2 * i + 1) * (j + 1)) as f64 * PI / 16.0).cos()))
        }),
        mod_a: overridden(
            std::array::from_fn(|i| modulation(16, 0.5, 64.0, i)),
            &MOD_A_OVERRIDES,
        ),
        mod_b: overridden(
            std::array::from_fn(|i| q23(0.5 / ((2 * i + 1) as f64 * PI / 32.0).cos())),
            &MOD_B_OVERRIDES,
        ),
        mod_c: overridden(
            std::array::from_fn(|i| modulation(32, 0.125, 128.0, i)),
            &MOD_C_OVERRIDES,
        ),
        mod64_a: overridden(
            std::array::from_fn(|i| modulation(32, 0.5, 128.0, i)),
            &MOD64_A_OVERRIDES,
        ),
        mod64_b: overridden(
            std::array::from_fn(|i| q23(0.5 / ((2 * i + 1) as f64 * PI / 64.0).cos())),
            &MOD64_B_OVERRIDES,
        ),
        mod64_c: overridden(
            std::array::from_fn(|i| modulation(64, 0.125 / std::f64::consts::SQRT_2, 256.0, i)),
            &MOD64_C_OVERRIDES,
        ),
    }
});

/// Sommes de paires : `out[i] = in[2i] + in[2i+1]`.
#[inline(always)]
fn sum_a(input: &[i32], output: &mut [i32]) {
    for (i, value) in output.iter_mut().enumerate() {
        *value = input[2 * i].wrapping_add(input[2 * i + 1]);
    }
}

/// `out[0] = in[0]`, `out[i] = in[2i] + in[2i−1]`.
#[inline(always)]
fn sum_b(input: &[i32], output: &mut [i32]) {
    output[0] = input[0];
    for i in 1..output.len() {
        output[i] = input[2 * i].wrapping_add(input[2 * i - 1]);
    }
}

/// Échantillons pairs.
#[inline(always)]
fn sum_c(input: &[i32], output: &mut [i32]) {
    for (i, value) in output.iter_mut().enumerate() {
        *value = input[2 * i];
    }
}

/// `out[0] = in[1]`, `out[i] = in[2i−1] + in[2i+1]`.
#[inline(always)]
fn sum_d(input: &[i32], output: &mut [i32]) {
    output[0] = input[1];
    for i in 1..output.len() {
        output[i] = input[2 * i - 1].wrapping_add(input[2 * i + 1]);
    }
}

#[inline(always)]
fn clip_all(values: &mut [i32]) {
    for value in values {
        *value = clip23(i64::from(*value));
    }
}

fn dct_a(tables: &DctTables, input: &[i32], output: &mut [i32]) {
    for (i, value) in output.iter_mut().enumerate().take(8) {
        let sum: i64 = (0..8)
            .map(|j| i64::from(tables.dct_a[i][j]) * i64::from(input[j]))
            .sum();
        *value = norm(sum, 23);
    }
}

fn dct_b(tables: &DctTables, input: &[i32], output: &mut [i32]) {
    for (i, value) in output.iter_mut().enumerate().take(8) {
        let mut sum = i64::from(input[0]) << 23;
        for j in 0..7 {
            sum += i64::from(tables.dct_b[i][j]) * i64::from(input[1 + j]);
        }
        *value = norm(sum, 23);
    }
}

/// Modulation d'une moitié : `out[i] = m[i]·(in[i] + in[n+i])`, puis
/// `out[n+i] = m[n+i]·(in[n−1−i] − in[2n−1−i])`.
fn modulate(coefficients: &[i32], input: &[i32], output: &mut [i32]) {
    let half = coefficients.len() / 2;
    for i in 0..half {
        output[i] = mul23(coefficients[i], input[i].wrapping_add(input[half + i]));
    }
    for i in half..2 * half {
        let k = 2 * half - 1 - i;
        output[i] = mul23(coefficients[i], input[k].wrapping_sub(input[half + k]));
    }
}

/// Modulation de la seconde moitié seulement, puis papillon.
fn modulate_butterfly(coefficients: &[i32], input: &mut [i32], output: &mut [i32]) {
    let half = coefficients.len();
    for i in 0..half {
        input[half + i] = mul23(coefficients[i], input[half + i]);
    }
    for i in 0..half {
        output[i] = input[i].wrapping_add(input[half + i]);
    }
    for i in half..2 * half {
        let k = 2 * half - 1 - i;
        output[i] = input[k].wrapping_sub(input[half + k]);
    }
}

/// Division par 4 des entrées fortes : renvoie le décalage appliqué.
fn prescale(input: &[i32], output: &mut [i32]) -> u32 {
    let magnitude = input
        .iter()
        .fold(0i32, |sum, &value| sum.wrapping_add(value.wrapping_abs()));
    let shift = if magnitude > 0x40_0000 { 2 } else { 0 };
    let round = if shift > 0 { 1 << (shift - 1) } else { 0 };
    for (value, &sample) in output.iter_mut().zip(input) {
        *value = sample.wrapping_add(round) >> shift;
    }
    shift
}

fn finish(values: &mut [i32], shift: u32, output: &mut [i32]) {
    for value in values.iter_mut() {
        *value = clip23(i64::from(*value) << shift);
    }
    let count = values.len();
    for i in 0..count / 2 {
        let k = count - 1 - i;
        output[i] = clip23(i64::from(values[i]) - i64::from(values[k]));
        output[count / 2 + i] = clip23(i64::from(values[i]) + i64::from(values[k]));
    }
}

/// DCT entière des 32 sous-bandes.
fn imdct_half_32(input: &[i32; 32], output: &mut [i32]) {
    let tables = &*TABLES;
    let mut a = [0i32; 32];
    let mut b = [0i32; 32];
    let shift = prescale(input, &mut a);
    sum_a(&a, &mut b[..16]);
    sum_b(&a, &mut b[16..]);
    clip_all(&mut b);
    sum_a(&b[..16], &mut a[..8]);
    sum_b(&b[..16], &mut a[8..16]);
    sum_c(&b[16..], &mut a[16..24]);
    sum_d(&b[16..], &mut a[24..]);
    clip_all(&mut a);
    dct_a(tables, &a[..8], &mut b[..8]);
    for block in 1..4 {
        dct_b(
            tables,
            &a[8 * block..8 * block + 8],
            &mut b[8 * block..8 * block + 8],
        );
    }
    clip_all(&mut b);
    modulate(&tables.mod_a, &b[..16], &mut a[..16]);
    modulate_butterfly(&tables.mod_b, &mut b[16..], &mut a[16..]);
    clip_all(&mut a);
    modulate(&tables.mod_c, &a, &mut b);
    finish(&mut b, shift, output);
}

/// DCT entière des 64 sous-bandes (X96).
fn imdct_half_64(input: &[i32; 64], output: &mut [i32]) {
    let tables = &*TABLES;
    let mut a = [0i32; 64];
    let mut b = [0i32; 64];
    let shift = prescale(input, &mut a);
    sum_a(&a, &mut b[..32]);
    sum_b(&a, &mut b[32..]);
    clip_all(&mut b);
    sum_a(&b[..32], &mut a[..16]);
    sum_b(&b[..32], &mut a[16..32]);
    sum_c(&b[32..], &mut a[32..48]);
    sum_d(&b[32..], &mut a[48..]);
    clip_all(&mut a);
    sum_a(&a[..16], &mut b[..8]);
    sum_b(&a[..16], &mut b[8..16]);
    for block in 1..4 {
        let source = &a[16 * block..16 * block + 16];
        let (even, odd) = b[16 * block..16 * block + 16].split_at_mut(8);
        sum_c(source, even);
        sum_d(source, odd);
    }
    clip_all(&mut b);
    dct_a(tables, &b[..8], &mut a[..8]);
    for block in 1..8 {
        dct_b(
            tables,
            &b[8 * block..8 * block + 8],
            &mut a[8 * block..8 * block + 8],
        );
    }
    clip_all(&mut a);
    modulate(&tables.mod_a, &a[..16], &mut b[..16]);
    for block in 1..4 {
        modulate_butterfly(
            &tables.mod_b,
            &mut a[16 * block..16 * block + 16],
            &mut b[16 * block..16 * block + 16],
        );
    }
    clip_all(&mut b);
    modulate(&tables.mod64_a, &b[..32], &mut a[..32]);
    modulate_butterfly(&tables.mod64_b, &mut b[32..], &mut a[32..]);
    clip_all(&mut a);
    modulate(&tables.mod64_c, &a, &mut b);
    finish(&mut b, shift, output);
}

/// État du banc entier d'un canal : historique circulaire des DCT et demi-sommes reportées.
pub(super) struct FixedSynthesis {
    history: Box<[i32; 1024]>,
    offset: usize,
    carry: [i32; 64],
}

impl FixedSynthesis {
    pub(super) fn new() -> Self {
        Self {
            history: Box::new([0; 1024]),
            offset: 0,
            carry: [0; 64],
        }
    }

    pub(super) fn reset(&mut self) {
        self.history.fill(0);
        self.offset = 0;
        self.carry = [0; 64];
    }

    /// 32 échantillons PCM 24 bits à partir d'un échantillon de chacune des 32 sous-bandes.
    pub(super) fn synthesize32(&mut self, perfect: bool, input: &[i32; 32], output: &mut [i32]) {
        let window = if perfect {
            &QMF32_PERFECT_FIXED
        } else {
            &QMF32_NONPERFECT_FIXED
        };
        let offset = self.offset;
        imdct_half_32(input, &mut self.history[offset..offset + 32]);
        let history = &self.history[..512];
        let at = |index: usize| i64::from(history[(offset + index) & 511]);
        for i in 0..16 {
            let mut a = i64::from(self.carry[i]) << 21;
            let mut b = i64::from(self.carry[i + 16]) << 21;
            let mut c = 0i64;
            let mut d = 0i64;
            for j in (0..512).step_by(64) {
                a += i64::from(window[i + j]) * at(i + j);
                b += i64::from(window[i + j + 16]) * at(15 - i + j);
                c += i64::from(window[i + j + 32]) * at(16 + i + j);
                d += i64::from(window[i + j + 48]) * at(31 - i + j);
            }
            output[i] = clip23(i64::from(norm(a, 21)));
            output[i + 16] = clip23(i64::from(norm(b, 21)));
            self.carry[i] = norm(c, 21);
            self.carry[i + 16] = norm(d, 21);
        }
        self.offset = (offset + 512 - 32) & 511;
    }

    /// 64 échantillons PCM 24 bits à partir des 64 sous-bandes du X96.
    pub(super) fn synthesize64(&mut self, input: &[i32; 64], output: &mut [i32]) {
        let window = &QMF64_FIXED;
        let offset = self.offset;
        imdct_half_64(input, &mut self.history[offset..offset + 64]);
        let history = &self.history[..];
        let at = |index: usize| i64::from(history[(offset + index) & 1023]);
        for i in 0..32 {
            let mut a = i64::from(self.carry[i]) << 20;
            let mut b = i64::from(self.carry[i + 32]) << 20;
            let mut c = 0i64;
            let mut d = 0i64;
            for j in (0..1024).step_by(128) {
                a += i64::from(window[i + j]) * at(i + j);
                b += i64::from(window[i + j + 32]) * at(31 - i + j);
                c += i64::from(window[i + j + 64]) * at(32 + i + j);
                d += i64::from(window[i + j + 96]) * at(63 - i + j);
            }
            output[i] = clip23(i64::from(norm(a, 20)));
            output[i + 32] = clip23(i64::from(norm(b, 20)));
            self.carry[i] = norm(c, 20);
            self.carry[i + 32] = norm(d, 20);
        }
        self.offset = (offset + 1024 - 64) & 1023;
    }
}

/// Interpolation entière × 64 du LFE : `decimated` commence par 8 échantillons d'historique ;
/// chacun des suivants donne 64 échantillons de `output`.
pub(super) fn interpolate_lfe_fixed(decimated: &[i32], output: &mut [i32]) {
    for (index, block) in output.chunks_exact_mut(64).enumerate() {
        let current = 8 + index;
        for j in 0..32 {
            let mut a = 0i64;
            let mut b = 0i64;
            for k in 0..8 {
                let sample = i64::from(decimated[current - k]);
                a += i64::from(LFE_FIR_64_FIXED[j * 8 + k]) * sample;
                b += i64::from(LFE_FIR_64_FIXED[255 - j * 8 - k]) * sample;
            }
            block[j] = clip23(i64::from(norm(a, 23)));
            block[32 + j] = clip23(i64::from(norm(b, 23)));
        }
    }
}

/// Suréchantillonnage × 2 du LFE interpolé (X96), sur place : l'entrée occupe la seconde
/// moitié de `buffer`, la sortie tout le tampon. Interpolation linéaire au quart et aux trois
/// quarts entre deux échantillons ; `history` garde le dernier de la trame.
pub(super) fn upsample_lfe_x96_fixed(buffer: &mut [i32], history: &mut i32) {
    let half = buffer.len() / 2;
    let mut previous = i64::from(*history);
    for index in 0..half {
        // Lu avant d'écrire : la sortie 2i + 1 ne rattrape jamais l'entrée half + i.
        let current = i64::from(buffer[half + index]);
        buffer[2 * index] = clip23(i64::from(norm(
            2_097_471 * current + 6_291_137 * previous,
            23,
        )));
        buffer[2 * index + 1] = clip23(i64::from(norm(
            6_291_137 * current + 2_097_471 * previous,
            23,
        )));
        previous = current;
    }
    *history = previous as i32;
}

#[cfg(test)]
#[path = "dts_qmf_fixed_tests.rs"]
mod tests;
