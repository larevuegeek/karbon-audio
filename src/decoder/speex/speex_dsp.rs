//! Calculs de libspeex en virgule flottante, opération par opération : simple précision
//! partout, sauf là où le C passe par un littéral ou une fonction en double précision
//! (`exp`, `sqrt`, constantes sans suffixe `f`), conversion comprise. Le produit scalaire
//! suit la version SSE (quatre sommes partielles), celle des bibliothèques compilées pour x86.
//! Les constantes reprennent les littéraux de libspeex chiffre pour chiffre (même arrondi).

// π/2 et les autres constantes restent les approximations écrites dans libspeex.
#![allow(clippy::excessive_precision, clippy::approx_constant)]

/// Générateur pseudo-aléatoire de libspeex (bruit uniforme d'écart type `std`).
pub(super) fn speex_rand(std: f32, seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let random = f32::from_bits(0x3F80_0000 | (*seed & 0x007F_FFFF));
    let random = (f64::from(random) - 1.5) as f32;
    (3.4642 * f64::from(std) * f64::from(random)) as f32
}

/// Cosinus approché (polynôme) des LSP.
pub(super) fn spx_cos(x: f32) -> f32 {
    const C1: f32 = 0.9999932946;
    const C2: f32 = -0.4999124376;
    const C3: f32 = 0.0414877472;
    const C4: f32 = -0.0012712095;
    if f64::from(x) < 1.570_796_326_8 {
        let x = x * x;
        C1 + x * (C2 + x * (C3 + C4 * x))
    } else {
        let x = (std::f64::consts::PI - f64::from(x)) as f32;
        let x = x * x;
        -(C1 + x * (C2 + x * (C3 + C4 * x)))
    }
}

/// Produit scalaire, longueur multiple de 8, dans l'ordre des quatre voies SSE.
pub(super) fn inner_prod(a: &[f32], b: &[f32], len: usize) -> f32 {
    let mut lanes = [0f32; 4];
    for block in 0..len.div_ceil(8) {
        let start = block * 8;
        for lane in 0..4 {
            lanes[lane] += a[start + lane] * b[start + lane];
        }
        for lane in 0..4 {
            lanes[lane] += a[start + 4 + lane] * b[start + 4 + lane];
        }
    }
    (lanes[0] + lanes[2]) + (lanes[1] + lanes[3])
}

pub(super) fn compute_rms(x: &[f32]) -> f32 {
    let mut sum = 0f32;
    for &value in x {
        sum += value * value;
    }
    (0.1 + f64::from(sum / x.len() as f32)).sqrt() as f32
}

/// Valeurs hors de [min, max] ramenées aux bornes, NaN à zéro.
pub(super) fn sanitize(values: &mut [f32], min: f32, max: f32) {
    for value in values {
        if !(*value >= min && *value <= max) {
            *value = if *value < min {
                min
            } else if *value > max {
                max
            } else {
                0.0
            };
        }
    }
}

/// Filtre de synthèse 1/A(z) ; `input` et `output` peuvent être le même tampon
/// (`input == None`).
pub(super) fn iir_mem16(input: Option<&[f32]>, output: &mut [f32], den: &[f32], mem: &mut [f32]) {
    let order = den.len();
    for index in 0..output.len() {
        let x = input.map_or(output[index], |input| input[index]);
        let y = x + mem[0];
        for j in 0..order - 1 {
            mem[j] = mem[j + 1] - y * den[j];
        }
        mem[order - 1] = 0.0 - y * den[order - 1];
        output[index] = y;
    }
}

/// Passe-haut de sortie (indice 1 : bande étroite seule, 3 : bande basse d'un mode large).
pub(super) fn highpass(samples: &mut [f32], filter: usize, mem: &mut [f32; 2]) {
    const POLES: [[f32; 3]; 5] = [
        [1.0, -1.911_2, 0.914_98],
        [1.0, -1.926_83, 0.930_71],
        [1.0, -1.933_38, 0.935_53],
        [1.0, -1.972_26, 0.973_32],
        [1.0, -1.37, 0.399],
    ];
    const ZEROS: [[f32; 3]; 5] = [
        [0.956_54, -1.913_09, 0.956_54],
        [0.964_46, -1.928_79, 0.964_46],
        [0.967_23, -1.934_45, 0.967_23],
        [0.986_45, -1.972_77, 0.986_45],
        [0.88, -1.76, 0.88],
    ];
    let (den, num) = (&POLES[filter.min(4)], &ZEROS[filter.min(4)]);
    for sample in samples {
        let x = *sample;
        let out = num[0] * x + mem[0];
        mem[0] = (mem[1] + num[1] * x) + (-den[1]) * out;
        mem[1] = num[2] * x + (-den[2]) * out;
        *sample = out;
    }
}

/// Élargissement de bande : coefficient `i` multiplié par gamma^(i+1).
pub(super) fn bw_lpc(gamma: f32, input: &[f32], output: &mut [f32]) {
    let mut factor = gamma;
    for (output, &input) in output.iter_mut().zip(input) {
        *output = factor * input;
        factor *= gamma;
    }
}

/// Filtre QMF de synthèse de libspeex (`m` coefficients, `x1` et `x2` de `n / 2` échantillons
/// chacun) ; la sortie de `n` échantillons peut écraser les entrées.
pub(super) fn qmf_synth(x1: &[f32], x2: &[f32], a: &[f32], y: &mut [f32], mem1: &mut [f32], mem2: &mut [f32]) {
    let m2 = a.len() / 2;
    let n2 = x1.len();
    let mut xx1 = vec![0f32; m2 + n2];
    let mut xx2 = vec![0f32; m2 + n2];
    for i in 0..n2 {
        xx1[i] = x1[n2 - 1 - i];
        xx2[i] = x2[n2 - 1 - i];
    }
    for i in 0..m2 {
        xx1[n2 + i] = mem1[2 * i + 1];
        xx2[n2 + i] = mem2[2 * i + 1];
    }
    for i in (0..n2).step_by(2) {
        let (mut y0, mut y1, mut y2, mut y3) = (0f32, 0f32, 0f32, 0f32);
        let mut x10 = xx1[n2 - 2 - i];
        let mut x20 = xx2[n2 - 2 - i];
        for j in (0..m2).step_by(2) {
            let (a0, a1) = (a[2 * j], a[2 * j + 1]);
            let x11 = xx1[n2 - 1 + j - i];
            let x21 = xx2[n2 - 1 + j - i];
            y0 += a0 * (x11 - x21);
            y1 += a1 * (x11 + x21);
            y2 += a0 * (x10 - x20);
            y3 += a1 * (x10 + x20);
            let (a0, a1) = (a[2 * j + 2], a[2 * j + 3]);
            x10 = xx1[n2 + j - i];
            x20 = xx2[n2 + j - i];
            y0 += a0 * (x10 - x20);
            y1 += a1 * (x10 + x20);
            y2 += a0 * (x11 - x21);
            y3 += a1 * (x11 + x21);
        }
        y[2 * i] = 2.0 * y0;
        y[2 * i + 1] = 2.0 * y1;
        y[2 * i + 2] = 2.0 * y2;
        y[2 * i + 3] = 2.0 * y3;
    }
    for i in 0..m2 {
        mem1[2 * i + 1] = xx1[i];
        mem2[2 * i + 1] = xx2[i];
    }
}

/// Filtres d'interpolation fractionnaire de la hauteur (amélioration perceptuelle).
const SHIFT_FILTERS: [[f32; 7]; 3] = [
    [-0.011_915, 0.046_995, -0.152_373, 0.614_108, 0.614_108, -0.152_373, 0.046_995],
    [-0.032_485_5, 0.085_976_8, -0.204_298_6, 0.964_029_7, 0.208_642, -0.030_205_4, -0.006_364_6],
    [-0.006_364_6, -0.030_205_4, 0.208_642, 0.964_029_7, -0.204_298_6, 0.085_976_8, -0.032_485_5],
];

/// Excitation passée (ou future, hauteur négative) décalée de la hauteur affinée au
/// quart d'échantillon ; `exc[base]` est l'échantillon courant.
fn interp_pitch(exc: &[f32], base: usize, interp: &mut [f32], pitch: isize, len: usize) {
    let at = |offset: isize| (base as isize + offset) as usize;
    let mut corr = [[0f32; 7]; 4];
    for i in 0..7 {
        corr[0][i] = inner_prod(&exc[base..], &exc[at(-pitch - 3 + i as isize)..], len);
    }
    for i in 0..3 {
        for j in 0..7usize {
            let i1 = 3usize.saturating_sub(j);
            let i2 = (10 - j).min(7);
            let mut sum = 0f32;
            for k in i1..i2 {
                sum += SHIFT_FILTERS[i][k] * corr[0][j + k - 3];
            }
            corr[i + 1][j] = sum;
        }
    }
    let (mut max_i, mut max_j) = (0, 0);
    let mut max_corr = corr[0][0];
    for (i, row) in corr.iter().enumerate() {
        for (j, &value) in row.iter().enumerate() {
            if value > max_corr {
                max_corr = value;
                max_i = i;
                max_j = j;
            }
        }
    }
    let lag = pitch - max_j as isize + 3;
    for (i, output) in interp.iter_mut().enumerate().take(len) {
        let i = i as isize;
        *output = if max_i > 0 {
            let mut sum = 0f32;
            for (k, &tap) in SHIFT_FILTERS[max_i - 1].iter().enumerate() {
                sum += exc[at(i - lag + k as isize - 3)] * tap;
            }
            sum
        } else {
            exc[at(i - lag)]
        };
    }
}

/// Filtre en peigne de l'amélioration perceptuelle, sur `nsf` échantillons à partir de
/// `exc[base]`.
pub(super) fn multicomb(exc: &[f32], base: usize, new_exc: &mut [f32], nsf: usize, pitch: usize, max_pitch: usize, comb_gain: f32) {
    let mut iexc = [0f32; 160];
    let current = &exc[base..base + nsf];
    let (first, second) = iexc.split_at_mut(nsf);
    interp_pitch(exc, base, first, pitch as isize, 80);
    let second_pitch = if pitch > max_pitch { 2 * pitch as isize } else { -(pitch as isize) };
    interp_pitch(exc, base, second, second_pitch, 80);

    let sqrt = |value: f32| f64::from(value).sqrt() as f32;
    let iexc0_mag = sqrt(1000.0 + inner_prod(&iexc, &iexc, nsf));
    let iexc1_mag = sqrt(1000.0 + inner_prod(&iexc[nsf..], &iexc[nsf..], nsf));
    let exc_mag = sqrt(1.0 + inner_prod(current, current, nsf));
    // Comparaisons écrites comme en C : un NaN traverse sans être remplacé.
    let floor = |value: f32, bound: f32| if value < bound { bound } else { value };
    let corr0 = floor(inner_prod(&iexc, current, nsf), 0.0);
    let corr1 = floor(inner_prod(&iexc[nsf..], current, nsf), 0.0);
    let pgain1 = if corr0 > iexc0_mag * exc_mag { 1.0 } else { corr0 / exc_mag / iexc0_mag };
    let pgain2 = if corr1 > iexc1_mag * exc_mag { 1.0 } else { corr1 / exc_mag / iexc1_mag };
    let gg1 = exc_mag / iexc0_mag;
    let gg2 = exc_mag / iexc1_mag;
    let (c1, c2) = if comb_gain > 0.0 {
        let c1 = (0.4 * f64::from(comb_gain) + 0.07) as f32;
        (c1, (0.5 + 1.72 * (f64::from(c1) - 0.07)) as f32)
    } else {
        (0.0, 0.0)
    };
    let g1 = floor(1.0 - c2 * pgain1 * pgain1, c1);
    let g2 = floor(1.0 - c2 * pgain2 * pgain2, c1);
    let g1 = c1 / g1;
    let g2 = c1 / g2;
    let (weight0, weight1) = if pitch > max_pitch { (0.7, 0.3) } else { (0.6, 0.6) };
    let gain0 = (weight0 * f64::from(g1 * gg1)) as f32;
    let gain1 = (weight1 * f64::from(g2 * gg2)) as f32;
    for i in 0..nsf {
        new_exc[i] = current[i] + (gain0 * iexc[i] + gain1 * iexc[i + nsf]);
    }
    let new_ener = floor(compute_rms(&new_exc[..nsf]), 1.0);
    let mut old_ener = floor(compute_rms(current), 1.0);
    if old_ener > new_ener {
        old_ener = new_ener;
    }
    let gain = old_ener / new_ener;
    for value in &mut new_exc[..nsf] {
        *value *= gain;
    }
}
