//! Synthèse hybride de la couche III (ISO/IEC 11172-3 § 2.4.3.4.10) : réordonnancement des
//! blocs courts, anti-repliement, IMDCT avec fenêtres et recouvrement, inversion de fréquence.
//! Les 576 raies d'un granule (`[18 · sb + k]`) deviennent 18 instants de 32 sous-bandes
//! (`[32 · t + sb]`), l'ordre que lit le banc polyphase.
//!
//! Les raies sont d'abord transposées (`[k][sb]`) : l'anti-repliement et l'IMDCT traitent
//! alors quatre sous-bandes voisines à la fois, une par voie, ce que le compilateur vectorise.
//!
//! L'IMDCT de 36 points se ramène à une DCT-IV de 18 points X[n] = Σ x[k] cos(π/18 (n+½)(k+½)) :
//! y[i] = X[i + 9] (i < 9), −X[26 − i] (9 ≤ i < 27), −X[i − 27] (27 ≤ i < 36).
//! De même, l'IMDCT de 12 points se ramène à une DCT-IV de 6 points :
//! y[i] = Y[i + 3] (i < 3), −Y[8 − i] (3 ≤ i < 9), −Y[i − 9] (9 ≤ i < 12).
//! Au-delà de la dernière raie non nulle, l'IMDCT est nulle : la sortie vaut le recouvrement.

use super::mpeg_audio_header::FrameHeader;
use super::mpeg_audio_layer3::{BlockType, GranuleChannel};
use super::mpeg_audio_layer3_tables::{
    Layer3Tables, MIXED_BANDS, MIXED_SWITCH, SHORT_WINDOW_BANDS,
};

/// Quatre valeurs traitées de front.
type Lanes = [f32; 4];

/// Recouvrement d'un canal : `[i][sb]`, 18 valeurs par sous-bande.
pub(super) type Overlap = [[f32; 32]; 18];

#[inline(always)]
fn lanes(f: impl Fn(usize) -> f32) -> Lanes {
    [f(0), f(1), f(2), f(3)]
}

/// Entrelace les trois fenêtres de chaque bande courte : la raie f de la fenêtre w passe en
/// 3f + w. Renvoie la nouvelle limite des raies non nulles.
pub(super) fn reorder_short(
    header: &FrameHeader,
    info: &GranuleChannel,
    samples: &mut [f32; 576],
) -> usize {
    let rate = header.sample_rate_index;
    let bands: &[usize] = if info.mixed {
        &MIXED_BANDS[rate][MIXED_SWITCH[rate]..]
    } else {
        &SHORT_WINDOW_BANDS[rate][..]
    };
    let rzero = info.rzero;
    let mut reordered = [0f32; 576];
    let first = bands[0];
    let mut position = first;
    let band_count = (bands.len() - 1) / 3;
    for band in 0..band_count {
        let edges = &bands[3 * band..3 * band + 4];
        if edges[0] >= rzero {
            break;
        }
        let width = edges[1] - edges[0];
        for line in 0..width {
            reordered[position] = samples[edges[0] + line];
            reordered[position + 1] = samples[edges[1] + line];
            reordered[position + 2] = samples[edges[2] + line];
            position += 3;
        }
    }
    samples[first..position].copy_from_slice(&reordered[first..position]);
    rzero.max(position)
}

/// Raies non nulles en `lines[..limit]` → instants `output[32 · t + sb]`, avec recouvrement.
pub(super) fn hybrid_synthesis(
    info: &GranuleChannel,
    lines: &[f32; 576],
    limit: usize,
    overlap: &mut Overlap,
    output: &mut [f32; 576],
    tables: &Layer3Tables,
) {
    let mut transposed = [[0f32; 32]; 18];
    let used = limit.div_ceil(18).min(32);
    for (sb, block) in lines.chunks_exact(18).take(used).enumerate() {
        for (k, &value) in block.iter().enumerate() {
            transposed[k][sb] = value;
        }
    }
    let active = antialias(info, &mut transposed, limit, tables)
        .div_ceil(18)
        .min(32);
    imdct(info, &transposed, active, overlap, output, tables);
    // Inversion de fréquence : un instant sur deux des sous-bandes impaires.
    for row in output.chunks_exact_mut(64) {
        for value in row[32..].iter_mut().skip(1).step_by(2) {
            *value = -*value;
        }
    }
}

/// Papillons d'anti-repliement entre sous-bandes voisines (blocs longs ; deux premières
/// sous-bandes des blocs mixtes). Renvoie la nouvelle limite des raies non nulles.
fn antialias(
    info: &GranuleChannel,
    lines: &mut [[f32; 32]; 18],
    limit: usize,
    tables: &Layer3Tables,
) -> usize {
    if limit == 0 {
        return 0;
    }
    let (boundaries, limit) = match (info.block_type, info.mixed) {
        (BlockType::Short, false) => return limit,
        (BlockType::Short, true) => (1, limit.max(36)),
        _ => {
            // Dernière sous-bande non nulle, puis la suivante qui reçoit le repliement.
            let last = (limit - 1) / 18;
            let bands = (last + 2).min(32);
            (bands - 1, (18 * bands).max(limit))
        }
    };
    // Frontière entre sb et sb + 1 : raie 17 − i de sb et raie i de sb + 1.
    for i in 0..8 {
        let (cs, ca) = (tables.antialias_cs[i], tables.antialias_ca[i]);
        let (head, tail) = lines.split_at_mut(17 - i);
        let upper_row = &mut head[i];
        let lower_row = &mut tail[0];
        for sb in 0..boundaries {
            let lower = lower_row[sb];
            let upper = upper_row[sb + 1];
            lower_row[sb] = lower * cs - upper * ca;
            upper_row[sb + 1] = upper * cs + lower * ca;
        }
    }
    limit
}

/// IMDCT, fenêtrage et recouvrement, quatre sous-bandes à la fois.
fn imdct(
    info: &GranuleChannel,
    lines: &[[f32; 32]; 18],
    active: usize,
    overlap: &mut Overlap,
    output: &mut [f32; 576],
    tables: &Layer3Tables,
) {
    let long_end = match (info.block_type, info.mixed) {
        (BlockType::Short, false) => 0,
        (BlockType::Short, true) => 2,
        _ => 32,
    };
    let window = match info.block_type {
        BlockType::Start => &tables.window_long[1],
        BlockType::End => &tables.window_long[2],
        _ => &tables.window_long[0],
    };
    for first in (0..32).step_by(4) {
        if first >= active {
            // Sous-bandes nulles : sortie = recouvrement, recouvrement remis à zéro.
            for (i, row) in overlap.iter_mut().enumerate() {
                output[32 * i + first..32 * i + first + 4].copy_from_slice(&row[first..first + 4]);
                row[first..first + 4].fill(0.0);
            }
            continue;
        }
        if first < long_end {
            // Les deux premières sous-bandes d'un bloc mixte prennent la fenêtre normale.
            let windows: [&[f32; 36]; 4] = std::array::from_fn(|lane| {
                if first + lane < 2 && (info.mixed || info.switch_point) {
                    &tables.window_long[0]
                } else {
                    window
                }
            });
            imdct_long(
                lines,
                first,
                (long_end - first).min(4),
                &windows,
                overlap,
                output,
                tables,
            );
        }
        for sb in first.max(long_end)..first + 4 {
            imdct_short(lines, sb, overlap, output, tables);
        }
    }
}

/// DCT-II de 9 points : X[m] = Σ x[k] cos(π(2k + 1)m/18), par symétrie x[k] ± x[8 − k].
#[inline(always)]
fn dct_ii_9(x: &[Lanes; 9], cos9: &[[f32; 4]; 9]) -> [Lanes; 9] {
    let sums: [Lanes; 4] = std::array::from_fn(|k| lanes(|l| x[k][l] + x[8 - k][l]));
    let differences: [Lanes; 4] = std::array::from_fn(|k| lanes(|l| x[k][l] - x[8 - k][l]));
    std::array::from_fn(|m| {
        let c = &cos9[m];
        if m % 2 == 0 {
            let sign = if m % 4 == 0 { 1.0 } else { -1.0 };
            lanes(|l| {
                sums[0][l] * c[0]
                    + sums[1][l] * c[1]
                    + sums[2][l] * c[2]
                    + sums[3][l] * c[3]
                    + sign * x[4][l]
            })
        } else {
            lanes(|l| {
                differences[0][l] * c[0]
                    + differences[1][l] * c[1]
                    + differences[2][l] * c[2]
                    + differences[3][l] * c[3]
            })
        }
    })
}

/// DCT-IV de 18 points X[n] = Σ x[k] cos(π/18 (n + ½)(k + ½)), sur quatre voies.
/// Avec y[k] = 2 cos(π(2k + 1)/72) x[k], la DCT-II de y vaut Y[m] = X[m] + X[m − 1] (Y[0] = 2X[0]) ;
/// cette DCT-II se scinde en une DCT-II de 9 points (indices pairs) et une DCT-IV de 9 points
/// (indices impairs), elle-même ramenée à une DCT-II de 9 points par la même identité.
#[inline(always)]
pub(super) fn dct_iv_18(x: &[Lanes; 18], tables: &Layer3Tables) -> [Lanes; 18] {
    let mut sums = [[0f32; 4]; 9];
    let mut differences = [[0f32; 4]; 9];
    for k in 0..9 {
        let (scale_low, scale_high, scale_odd) =
            (tables.scale72[k], tables.scale72[17 - k], tables.scale36[k]);
        for l in 0..4 {
            let a = x[k][l] * scale_low;
            let b = x[17 - k][l] * scale_high;
            sums[k][l] = a + b;
            differences[k][l] = (a - b) * scale_odd;
        }
    }
    let even = dct_ii_9(&sums, &tables.cos9);
    let odd = dct_ii_9(&differences, &tables.cos9);
    let mut y = [[0f32; 4]; 18];
    let mut previous = lanes(|l| odd[0][l] * 0.5);
    y[0] = even[0];
    y[1] = previous;
    for p in 1..9 {
        previous = lanes(|l| odd[p][l] - previous[l]);
        y[2 * p] = even[p];
        y[2 * p + 1] = previous;
    }
    let mut output = [[0f32; 4]; 18];
    let mut previous = lanes(|l| y[0][l] * 0.5);
    output[0] = previous;
    for m in 1..18 {
        previous = lanes(|l| y[m][l] - previous[l]);
        output[m] = previous;
    }
    output
}

/// Quatre IMDCT de 36 points (sous-bandes `first..first + 4`), fenêtre propre à chaque voie ;
/// seules les `count` premières voies sont rendues (bloc mixte : les suivantes sont courtes).
fn imdct_long(
    lines: &[[f32; 32]; 18],
    first: usize,
    count: usize,
    windows: &[&[f32; 36]; 4],
    overlap: &mut Overlap,
    output: &mut [f32; 576],
    tables: &Layer3Tables,
) {
    let input: [Lanes; 18] =
        std::array::from_fn(|k| lines[k][first..first + 4].try_into().unwrap());
    let x = dct_iv_18(&input, tables);
    for i in 0..18 {
        // y[i] pour la sortie, y[18 + i] pour le recouvrement.
        let value = if i < 9 {
            x[i + 9]
        } else {
            lanes(|l| -x[26 - i][l])
        };
        let kept = if i < 9 {
            lanes(|l| -x[8 - i][l])
        } else {
            lanes(|l| -x[i - 9][l])
        };
        let row = &mut overlap[i][first..first + 4];
        let out = &mut output[32 * i + first..32 * i + first + 4];
        if count == 4 {
            for l in 0..4 {
                out[l] = row[l] + value[l] * windows[l][i];
                row[l] = kept[l] * windows[l][18 + i];
            }
        } else {
            for l in 0..count {
                out[l] = row[l] + value[l] * windows[l][i];
                row[l] = kept[l] * windows[l][18 + i];
            }
        }
    }
}

/// Trois IMDCT de 12 points d'une sous-bande (raies entrelacées `3k + w`), posées à 6 + 6w.
fn imdct_short(
    lines: &[[f32; 32]; 18],
    sb: usize,
    overlap: &mut Overlap,
    output: &mut [f32; 576],
    tables: &Layer3Tables,
) {
    let window = &tables.window_short;
    let mut result = [0f32; 36];
    for w in 0..3 {
        let mut y = [0f32; 6];
        for k in 0..6 {
            let value = lines[3 * k + w][sb];
            for (sum, &c) in y.iter_mut().zip(&tables.cos6[k]) {
                *sum += value * c;
            }
        }
        let base = 6 + 6 * w;
        for i in 0..3 {
            result[base + i] += y[i + 3] * window[i];
        }
        for i in 3..9 {
            result[base + i] -= y[8 - i] * window[i];
        }
        for i in 9..12 {
            result[base + i] -= y[i - 9] * window[i];
        }
    }
    for i in 0..18 {
        output[32 * i + sb] = result[i] + overlap[i][sb];
        overlap[i][sb] = result[i + 18];
    }
}

#[cfg(test)]
#[path = "mpeg_audio_hybrid_tests.rs"]
mod tests;
