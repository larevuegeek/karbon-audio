//! Transformées du post-filtre WMA Voice.
//!
//! La référence (FFmpeg, `libavutil/tx`) obtient la DCT-I et la DST-I de 64 points par une
//! TFD réelle de longueur 126 ou 130 (≡ 2 mod 4). Son algorithme s'écarte de la définition
//! sur les sorties 31 et 32 (une composante pré-multipliée par l'échelle est réutilisée) et
//! laisse en position 64 de la DST une valeur intermédiaire (partie imaginaire du coefficient
//! 64 de la TFD complexe sous-jacente) que le décodeur lit ensuite. Ces trois valeurs sont
//! reproduites à part ; les autres suivent les définitions exactes, en double précision.
//!
//! La TFD réelle directe de 128 points (spectre des LPC inclinées) est en revanche refaite
//! opération par opération, en simple précision. Le post-filtre en tire des indices par
//! arrondi (`lrint`) et par troncature ; un spectre exact s'écarte de celui de la référence
//! d'assez d'ulp, dans les bandes de faible énergie, pour faire basculer ces indices près
//! des seuils, et un seul basculement coûte jusqu'à −40 dB sur la demi-trame. La référence
//! calcule une FFT complexe de 64 points à séparation de base (« split-radix »), puis la
//! recombinaison réelle. Ses arrondis dépendent du jeu d'instructions choisi à l'exécution :
//! C, AVX et FMA3 donnent trois sorties distinctes (environ 72 dB d'écart entre elles sur le
//! fichier 19K). Le chemin reproduit ici est celui de FMA3, retenu sur tout processeur
//! x86-64 qui l'offre : torsions √½ en « somme puis produit », terme croisé fusionné dans
//! les torsions π/8 du noyau de 16 points, terme en cosinus fusionné dans la recombinaison
//! de 64 points ; recombinaison de 32 points et recombinaison réelle sans fusion.

use std::f64::consts::PI;

pub(super) struct Transforms {
    /// Permutation d'entrée de la FFT à séparation de base (lecture `z[i] = x[map[i]]`).
    fft_map: [usize; 64],
    /// cos(2πi/N) pour i < N/4, suivi d'un zéro, avec N = 16, 32, 64.
    tab16: [f32; 5],
    tab32: [f32; 9],
    tab64: [f32; 17],
    /// Torsions de la recombinaison réelle : cos(2πi/128) et −sin(2πi/128), i < 32.
    rdft_cos: [f32; 32],
    rdft_sin: [f32; 32],
    /// cos et sin de 2πkn/128 : 64 lignes k de 128 valeurs n (TFD inverse).
    cos128: Vec<f64>,
    sin128: Vec<f64>,
    /// cos et sin de 2πj/N pour N = 126, 130.
    cos126: Vec<f64>,
    sin126: Vec<f64>,
    cos130: Vec<f64>,
    sin130: Vec<f64>,
    /// Matrices 64 × 64 de la DCT-I et de la DST-I (échelle 1/64 comprise), transposées :
    /// ligne n = contribution de l'entrée n à chaque sortie (boucles vectorisables).
    dct: Vec<f64>,
    dst: Vec<f64>,
}

fn table(length: usize, function: fn(f64) -> f64) -> Vec<f64> {
    (0..length).map(|j| function(2.0 * PI * j as f64 / length as f64)).collect()
}

/// Coefficient `k` de la TFD directe de la suite complexe `(input[2n], input[2n + 1])`.
fn dft_bin(input: &[f64], k: usize, cos: &[f64], sin: &[f64]) -> (f64, f64) {
    let length = cos.len() / 2;
    let (mut re, mut im) = (0.0, 0.0);
    let mut j = 0;
    for n in 0..length {
        let (xr, xi) = (input[2 * n], input[2 * n + 1]);
        // e^{-2iπkn/L} avec L = length : angle pris dans la table de 2L points.
        if n > 0 {
            j = (j + 2 * k) % (2 * length);
        }
        let (c, s) = (cos[j], -sin[j]);
        re += xr * c - xi * s;
        im += xr * s + xi * c;
    }
    (re, im)
}

impl Transforms {
    pub(super) fn new() -> Self {
        let cos126 = table(126, f64::cos);
        let sin130 = table(130, f64::sin);
        let mut dct = vec![0.0; 64 * 64];
        let mut dst = vec![0.0; 64 * 64];
        for k in 0..64 {
            dct[k * 64] = 1.0 / 64.0;
            dct[k * 64 + 63] = if k & 1 == 0 { 1.0 } else { -1.0 } / 64.0;
            for n in 1..63 {
                dct[k * 64 + n] = 2.0 * cos126[(k * n) % 126] / 64.0;
            }
            for i in 1..=64 {
                dst[k * 64 + i - 1] = 2.0 * sin130[((k + 1) * i) % 130] / 64.0;
            }
        }
        let transpose = |matrix: &[f64]| -> Vec<f64> { (0..64 * 64).map(|i| matrix[(i % 64) * 64 + i / 64]).collect() };
        let (dct, dst) = (transpose(&dct), transpose(&dst));
        let angle = |i: usize| 2.0 * PI * (((i / 128) * (i % 128)) % 128) as f64 / 128.0;
        let step = 2.0 * PI / 128.0;
        Self {
            fft_map: std::array::from_fn(|i| (-split_radix_permutation(i, 64) & 63) as usize),
            tab16: quarter_cosines(),
            tab32: quarter_cosines(),
            tab64: quarter_cosines(),
            rdft_cos: std::array::from_fn(|i| (i as f64 * step).cos() as f32),
            rdft_sin: std::array::from_fn(|i| -(((128 - 4 * i) as f64 / 4.0) * step).cos() as f32),
            cos128: (0..64 * 128).map(|i| angle(i).cos()).collect(),
            sin128: (0..64 * 128).map(|i| angle(i).sin()).collect(),
            cos126,
            sin126: table(126, f64::sin),
            cos130: table(130, f64::cos),
            sin130,
            dct,
            dst,
        }
    }

    /// TFD réelle directe de 128 points, non normalisée, en simple précision et dans l'ordre
    /// des opérations de la référence : (re, im) de 0 à 64 à plat, parties imaginaires du
    /// continu et de Nyquist nulles.
    pub(super) fn rdft(&self, input: &[f32], output: &mut [f32; 130]) {
        let mut data = [Complex::default(); 65];
        for (slot, &index) in data.iter_mut().zip(&self.fft_map) {
            *slot = Complex {
                re: input[2 * index],
                im: input[2 * index + 1],
            };
        }
        fft16(&mut data[..16], &self.tab16);
        fft8(&mut data[16..24]);
        fft8(&mut data[24..32]);
        combine(&mut data[..32], &self.tab32, 4, false);
        fft16(&mut data[32..48], &self.tab16);
        fft16(&mut data[48..64], &self.tab16);
        combine(&mut data[..64], &self.tab64, 8, true);
        // Séparation des spectres pair et impair, torsion du second, puis somme.
        let dc = data[0].re;
        data[0].re = dc + data[0].im;
        data[0].im = dc - data[0].im;
        data[32].im = -data[32].im;
        for i in 1..32 {
            let (a, b) = (data[i], data[64 - i]);
            let even_re = 0.5 * (a.re + b.re);
            let even_im = -0.5 * (a.im - b.im);
            let odd_re = 0.5 * (a.im + b.im);
            let odd_im = -0.5 * (a.re - b.re);
            let (re, im) = cmul(odd_re, odd_im, self.rdft_cos[i], self.rdft_sin[i]);
            data[i] = Complex {
                re: even_re + re,
                im: im - even_im,
            };
            data[64 - i] = Complex {
                re: even_re - re,
                im: im + even_im,
            };
        }
        data[64] = Complex {
            re: data[0].im,
            im: 0.0,
        };
        data[0].im = 0.0;
        for (k, value) in data.iter().enumerate() {
            output[2 * k] = value.re;
            output[2 * k + 1] = value.im;
        }
    }

    /// TFD réelle inverse de 128 points, non normalisée, réduite aux `count` premières sorties ;
    /// la composante de Nyquist est lue en position 128, la partie imaginaire du continu ignorée.
    pub(super) fn irdft(&self, input: &[f32], output: &mut [f32], count: usize) {
        let count = count.min(128);
        let mut values = [0f64; 128];
        for (n, value) in values[..count].iter_mut().enumerate() {
            let sign = if n & 1 == 0 { 1.0 } else { -1.0 };
            *value = f64::from(input[0]) + sign * f64::from(input[128]);
        }
        for k in 1..64 {
            let (re, im) = (2.0 * f64::from(input[2 * k]), 2.0 * f64::from(input[2 * k + 1]));
            let (cos, sin) = (&self.cos128[k * 128..k * 128 + count], &self.sin128[k * 128..k * 128 + count]);
            for n in 0..count {
                values[n] += re * cos[n] - im * sin[n];
            }
        }
        for (slot, value) in output[..count].iter_mut().zip(&values) {
            *slot = *value as f32;
        }
    }

    /// DCT-I de 64 points à l'échelle 1/64, telle que la calcule la référence.
    pub(super) fn dct_i(&self, input: &[f32], output: &mut [f32]) {
        let source: [f64; 64] = std::array::from_fn(|n| f64::from(input[n]));
        let mut values = [0f64; 64];
        for (row, &value) in self.dct.chunks_exact(64).zip(&source) {
            for k in 0..64 {
                values[k] += value * row[k];
            }
        }
        for k in 0..64 {
            output[k] = values[k] as f32;
        }
        // Sorties 31 et 32 de l'algorithme de la référence.
        let mut sequence = [0f64; 126];
        for i in 0..63 {
            sequence[i] = source[i];
            if i > 0 {
                sequence[126 - i] = source[i];
            }
        }
        sequence[63] = source[63];
        let m = 1.0 / 64.0;
        let (mut sf_re, sf_im) = dft_bin(&sequence, 31, &self.cos126, &self.sin126);
        let (sl_re, sl_im) = dft_bin(&sequence, 32, &self.cos126, &self.sin126);
        sf_re *= m;
        let t0 = 0.5 * m * (sf_re + sl_re);
        let t1 = 0.5 * m * (sf_im + sl_im);
        let t2 = -0.5 * m * (sf_re - sl_re);
        let step = 2.0 * PI / 126.0;
        let t3 = t1 * (31.0 * step).cos() + t2 * ((126.0 - 124.0) / 4.0 * step).cos();
        output[31] = (t0 + t3) as f32;
        output[32] = ((t0 - t3) * (1.0 / m)) as f32;
    }

    /// DST-I de 64 points à l'échelle 1/64, telle que la calcule la référence ; `output[64]`
    /// reçoit la valeur intermédiaire laissée par la référence.
    pub(super) fn dst_i(&self, input: &[f32], output: &mut [f32]) {
        let source: [f64; 64] = std::array::from_fn(|n| f64::from(input[n]));
        let mut values = [0f64; 64];
        for (row, &value) in self.dst.chunks_exact(64).zip(&source) {
            for k in 0..64 {
                values[k] += value * row[k];
            }
        }
        for k in 0..64 {
            output[k] = values[k] as f32;
        }
        let mut sequence = [0f64; 130];
        for i in 1..65 {
            sequence[i] = -source[i - 1];
            sequence[130 - i] = source[i - 1];
        }
        let m = 1.0 / 64.0;
        let (mut sf_re, sf_im) = dft_bin(&sequence, 32, &self.cos130, &self.sin130);
        let (sl_re, sl_im) = dft_bin(&sequence, 33, &self.cos130, &self.sin130);
        let (_, garbage) = dft_bin(&sequence, 64, &self.cos130, &self.sin130);
        sf_re *= m;
        let t0 = -0.5 * m * (sf_im - sl_im);
        let t1 = 0.5 * m * (sf_im + sl_im);
        let t2 = -0.5 * m * (sf_re - sl_re);
        let step = 2.0 * PI / 130.0;
        let t3 = t1 * -(((130.0 - 128.0) / 4.0) * step).cos() + t2 * (32.0 * step).cos();
        output[31] = (t3 - t0) as f32;
        output[32] = (t0 + t3) as f32;
        output[64] = garbage as f32;
    }
}

#[cfg(test)]
#[path = "wma_voice_transforms_tests.rs"]
mod tests;

// ----- FFT complexe de 64 points en simple précision (chemin FMA3 de la référence) -----

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f32,
    im: f32,
}

/// Rang de `i` dans l'ordre d'entrée de la FFT à séparation de base (sens direct).
fn split_radix_permutation(i: usize, length: usize) -> i64 {
    let length = length >> 1;
    if length <= 1 {
        return (i & 1) as i64;
    }
    if i & length == 0 {
        return split_radix_permutation(i, length) * 2;
    }
    let length = length >> 1;
    split_radix_permutation(i, length) * 4 + 1 - 2 * i64::from(i & length == 0)
}

/// cos(2πi/N) pour i < N/4, suivi d'un zéro (N = 4 × (taille − 1)).
fn quarter_cosines<const SIZE: usize>() -> [f32; SIZE] {
    let length = 4 * (SIZE - 1);
    std::array::from_fn(|i| {
        if i + 1 < SIZE {
            (2.0 * PI * i as f64 / length as f64).cos() as f32
        } else {
            0.0
        }
    })
}

/// Produit complexe a × b, chaque produit arrondi.
#[inline]
fn cmul(are: f32, aim: f32, bre: f32, bim: f32) -> (f32, f32) {
    (are * bre - aim * bim, are * bim + aim * bre)
}

/// Produit complexe dont le terme en `bre` est fusionné (FMA), l'autre arrondi.
#[inline]
fn cmul_fused_real(are: f32, aim: f32, bre: f32, bim: f32) -> (f32, f32) {
    (are.mul_add(bre, -(aim * bim)), aim.mul_add(bre, are * bim))
}

/// Produit complexe dont le terme en `bim` est fusionné (FMA), l'autre arrondi.
#[inline]
fn cmul_fused_cross(are: f32, aim: f32, bre: f32, bim: f32) -> (f32, f32) {
    ((-aim).mul_add(bim, are * bre), are.mul_add(bim, aim * bre))
}

/// Papillons de la séparation de base, `z[a2]` et `z[a3]` déjà tordus en `[t1, t2, t5, t6]`.
#[inline]
fn butterflies(z: &mut [Complex], [a0, a1, a2, a3]: [usize; 4], [t1, t2, t5, t6]: [f32; 4]) {
    let (r0, i0, r1, i1) = (z[a0].re, z[a0].im, z[a1].re, z[a1].im);
    let (t3, t5) = (t5 - t1, t5 + t1);
    z[a2].re = r0 - t5;
    z[a0].re = r0 + t5;
    z[a3].im = i1 - t3;
    z[a1].im = i1 + t3;
    let (t4, t6) = (t2 - t6, t2 + t6);
    z[a3].re = r1 - t4;
    z[a1].re = r1 + t4;
    z[a2].im = i0 - t6;
    z[a0].im = i0 + t6;
}

/// Torsion de `z[a2]` par (wre, −wim) et de `z[a3]` par (wre, wim), puis papillons.
#[inline]
fn transform(z: &mut [Complex], a: [usize; 4], wre: f32, wim: f32, product: fn(f32, f32, f32, f32) -> (f32, f32)) {
    let (t1, t2) = product(z[a[2]].re, z[a[2]].im, wre, -wim);
    let (t5, t6) = product(z[a[3]].re, z[a[3]].im, wre, wim);
    butterflies(z, a, [t1, t2, t5, t6]);
}

/// Torsion √½ : somme (ou différence) des composantes, puis un seul produit.
#[inline]
fn transform_half(z: &mut [Complex], a: [usize; 4], c: f32) {
    let (x, y) = (z[a[2]], z[a[3]]);
    let t = [(x.re + x.im) * c, (x.im - x.re) * c, (y.re - y.im) * c, (y.re + y.im) * c];
    butterflies(z, a, t);
}

fn fft4(z: &mut [Complex]) {
    let s = [z[0], z[1], z[2], z[3]];
    let (t3, t1) = (s[0].re - s[1].re, s[0].re + s[1].re);
    let (t8, t6) = (s[3].re - s[2].re, s[3].re + s[2].re);
    z[2].re = t1 - t6;
    z[0].re = t1 + t6;
    let (t4, t2) = (s[0].im - s[1].im, s[0].im + s[1].im);
    let (t7, t5) = (s[2].im - s[3].im, s[2].im + s[3].im);
    z[3].im = t4 - t8;
    z[1].im = t4 + t8;
    z[3].re = t3 - t7;
    z[1].re = t3 + t7;
    z[2].im = t2 - t5;
    z[0].im = t2 + t5;
}

fn fft8(z: &mut [Complex]) {
    let half = std::f64::consts::FRAC_1_SQRT_2 as f32;
    let s = [z[4], z[5], z[6], z[7]];
    fft4(&mut z[..4]);
    let t1 = s[0].re + s[1].re;
    z[5].re = s[0].re - s[1].re;
    let t2 = s[0].im + s[1].im;
    z[5].im = s[0].im - s[1].im;
    let t5 = s[2].re + s[3].re;
    z[7].re = s[2].re - s[3].re;
    let t6 = s[2].im + s[3].im;
    z[7].im = s[2].im - s[3].im;
    butterflies(z, [0, 2, 4, 6], [t1, t2, t5, t6]);
    transform_half(z, [1, 3, 5, 7], half);
}

fn fft16(z: &mut [Complex], tab: &[f32; 5]) {
    fft8(&mut z[..8]);
    fft4(&mut z[8..12]);
    fft4(&mut z[12..16]);
    let t = [z[8].re, z[8].im, z[12].re, z[12].im];
    butterflies(z, [0, 4, 8, 12], t);
    transform_half(z, [2, 6, 10, 14], tab[2]);
    transform(z, [1, 5, 9, 13], tab[1], tab[3], cmul_fused_cross);
    transform(z, [3, 7, 11, 15], tab[3], tab[1], cmul_fused_cross);
}

/// Recombinaison d'une demi-FFT (`z[..4 len]`) et de deux quarts (`z[4 len..]`) ; `cos`
/// sert aussi, lue à rebours, de table des sinus.
fn combine(z: &mut [Complex], cos: &[f32], len: usize, fused: bool) {
    let product = if fused { cmul_fused_real } else { cmul };
    let (o1, o2, o3) = (2 * len, 4 * len, 6 * len);
    let mut base = 0;
    while base < 2 * len {
        for (k, w) in [(0, 7), (2, 5), (4, 3), (6, 1), (1, 6), (3, 4), (5, 2), (7, 0)] {
            let b = base + k;
            transform(z, [b, b + o1, b + o2, b + o3], cos[b], cos[o1 - 7 - base + w], product);
        }
        base += 8;
    }
}
