//! Quantification vectorielle pyramidale de CELT (RFC 6716, section 4.3.4) : décodage de
//! l'index combinatoire, normalisation et rotation d'étalement.

use super::opus_range_decoder::OpusRangeDecoder;

/// Plus grande bande (bande 20 en 20 ms) et plus grand nombre de pulsations.
pub(crate) const MAX_BAND_SIZE: usize = 176;
const MAX_PULSES: usize = 128;

pub(crate) const SPREAD_NONE: usize = 0;
pub(crate) const SPREAD_AGGRESSIVE: usize = 3;

/// Générateur congruentiel de la référence.
#[inline(always)]
pub(crate) fn lcg_rand(seed: u32) -> u32 {
    seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

/// Ligne `n` de U(n, k) pour k ≤ `pulses + 1` (V(n, k) = U(n, k) + U(n, k + 1)).
fn pvq_row(n: usize, pulses: usize, row: &mut [u32]) {
    let len = pulses + 2;
    row[0] = 0;
    row[1] = 1;
    for k in 2..len {
        row[k] = (2 * k as u32).wrapping_sub(1);
    }
    for _ in 2..n {
        // u[i][j] = u[i-1][j] + u[i][j-1] + u[i-1][j-1], base 1.
        let mut carry = 1u32;
        for j in 1..len - 1 {
            let next = row[j + 1].wrapping_add(row[j]).wrapping_add(carry);
            row[j] = carry;
            carry = next;
        }
        row[len - 1] = carry;
    }
}

/// Largeur d'une ligne de la table U : k ≤ `MAX_PULSES + 1`.
const ROW: usize = MAX_PULSES + 2;

/// Table U(n, k) pour n ≤ `MAX_BAND_SIZE`, calculée une fois : les lignes successives de
/// `cwrsi` sont lues au lieu d'être recalculées à chaque position.
fn pvq_table() -> &'static [u32] {
    static TABLE: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![0u32; (MAX_BAND_SIZE + 1) * ROW];
        let mut row = [0u32; ROW];
        for n in 2..=MAX_BAND_SIZE {
            pvq_row(n, MAX_PULSES, &mut row);
            table[n * ROW..(n + 1) * ROW].copy_from_slice(&row);
        }
        // Ligne n = 1 : U(1, 0) = 0, U(1, k) = 1.
        table[ROW + 1..2 * ROW].fill(1);
        table
    })
}

/// Décode `pulses` pulsations dans `output` (n ≥ 2 positions).
fn decode_pulses(output: &mut [i32], pulses: usize, range: &mut OpusRangeDecoder) {
    let table = pvq_table();
    let n = output.len().min(MAX_BAND_SIZE);
    let row = &table[n * ROW..(n + 1) * ROW];
    let total = row[pulses].wrapping_add(row[pulses + 1]);
    let index = if total > 1 { range.decode_uint(total) } else { 0 };
    index_to_pulses(&mut output[..n], pulses, index, table);
}

/// Vecteur d'indice `index` parmi ceux de `pulses` pulsations (`cwrsi`).
fn index_to_pulses(output: &mut [i32], pulses: usize, index: u32, table: &[u32]) {
    let mut index = index;
    let mut k = pulses;
    let n = output.len();
    for (j, value) in output.iter_mut().enumerate() {
        let row = &table[(n - j) * ROW..(n - j + 1) * ROW];
        let mut p = row[k + 1];
        let negative = index >= p;
        if negative {
            index -= p;
        }
        let previous = k;
        p = row[k];
        while p > index && k > 0 {
            k -= 1;
            p = row[k];
        }
        index = index.wrapping_sub(p);
        let magnitude = (previous - k) as i32;
        *value = if negative { -magnitude } else { magnitude };
    }
}

fn rotate(x: &mut [f32], stride: usize, c: f32, s: f32) {
    let len = x.len();
    if len <= stride {
        return;
    }
    for i in 0..len - stride {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 - s * x2;
    }
    if len < 2 * stride + 1 {
        return;
    }
    for i in (0..=len - 2 * stride - 1).rev() {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 - s * x2;
    }
}

/// Rotation d'étalement inverse (`exp_rotation` avec dir = -1).
fn exp_rotation(x: &mut [f32], blocks: usize, pulses: usize, spread: usize) {
    const SPREAD_FACTOR: [usize; 3] = [15, 10, 5];
    let len = x.len();
    if 2 * pulses >= len || spread == SPREAD_NONE {
        return;
    }
    let factor = SPREAD_FACTOR[spread - 1];
    let gain = len as f32 / (len + factor * pulses) as f32;
    let theta = 0.5 * (gain * gain);
    let c = (std::f64::consts::FRAC_PI_2 * f64::from(theta)).cos() as f32;
    let s = (std::f64::consts::FRAC_PI_2 * f64::from(1.0 - theta)).cos() as f32;
    let mut stride2 = 0;
    if len >= 8 * blocks {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * blocks + (blocks >> 2) < len {
            stride2 += 1;
        }
    }
    let block_len = len / blocks;
    for block in x.chunks_exact_mut(block_len).take(blocks) {
        if stride2 != 0 {
            rotate(block, stride2, s, c);
        }
        rotate(block, 1, c, s);
    }
}

/// Décodage d'un vecteur : `x` reçoit le vecteur normalisé multiplié par `gain`.
/// Rend le masque des blocs non nuls (anti-effondrement).
pub(crate) fn decode_vector(
    x: &mut [f32],
    pulses: usize,
    spread: usize,
    blocks: usize,
    gain: f32,
    range: &mut OpusRangeDecoder,
    scratch: &mut PvqScratch,
) -> u32 {
    let n = x.len();
    let pulses = pulses.min(MAX_PULSES);
    let values = &mut scratch.values[..n];
    decode_pulses(values, pulses, range);
    let mut energy = 0f32;
    for &value in values.iter() {
        energy += (value as f32) * (value as f32);
    }
    let g = (1.0 / energy.sqrt()) * gain;
    for (out, &value) in x.iter_mut().zip(values.iter()) {
        *out = g * value as f32;
    }
    exp_rotation(x, blocks, pulses, spread);
    if blocks <= 1 {
        return 1;
    }
    let block_len = n / blocks;
    let mut mask = 0;
    for (block, chunk) in values.chunks_exact(block_len).take(blocks).enumerate() {
        if chunk.iter().any(|&value| value != 0) {
            mask |= 1 << block;
        }
    }
    mask
}

/// Renormalise `x` à la norme `gain`.
pub(crate) fn renormalise(x: &mut [f32], gain: f32) {
    let mut energy = 1e-15f32;
    for &value in x.iter() {
        energy += value * value;
    }
    let g = (1.0 / energy.sqrt()) * gain;
    for value in x.iter_mut() {
        *value *= g;
    }
}

/// Tampon du décodage PVQ, préalloué.
pub(crate) struct PvqScratch {
    values: Vec<i32>,
}

impl PvqScratch {
    pub(crate) fn new() -> Self {
        pvq_table();
        Self { values: vec![0; MAX_BAND_SIZE] }
    }
}

#[cfg(test)]
#[path = "opus_celt_pvq_tests.rs"]
mod tests;
