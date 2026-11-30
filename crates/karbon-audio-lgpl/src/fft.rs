//! FFT complexe directe en base mixte (8, 4, 2, 3, 5) selon Stockham : chaque étage lit un tampon
//! et écrit l'autre, la sortie arrive dans l'ordre naturel sans permutation de bits.
//! Parties réelles et imaginaires sont rangées dans deux plans séparés et les étages de base 2,
//! 4 et 8 travaillent par paquets de quatre valeurs (`Lane`) que le compilateur vectorise.
//! Tailles utilisées : 512 et 64 (trames de 1024), 480 et 60 (trames de 960).
//! (Copie de `src/decoder/aac/aac_fft.rs` de karbon-audio, MIT OR Apache-2.0 : ce crate ne dépend pas
//! de karbon-audio. Seules les fonctions utiles au WMA servent.)

#![allow(dead_code)]

use std::f64::consts::PI;

/// Signal complexe en deux plans.
pub(crate) struct SplitBuffer {
    pub re: Vec<f32>,
    pub im: Vec<f32>,
}

impl SplitBuffer {
    pub(crate) fn new(length: usize) -> Self {
        Self {
            re: vec![0.0; length],
            im: vec![0.0; length],
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Stage {
    radix: usize,
    /// Nombre de papillons distincts (longueur restante divisée par la base).
    span: usize,
    /// Écart entre deux éléments d'une même sous-suite.
    stride: usize,
    /// Facteurs de rotation de l'étage, rangés par puissance k puis par papillon p.
    twiddles: usize,
}

pub(crate) struct Fft {
    size: usize,
    stages: Vec<Stage>,
    twiddle_re: Vec<f32>,
    twiddle_im: Vec<f32>,
}

impl Fft {
    /// `size` doit se factoriser en 2, 3 et 5.
    pub(crate) fn new(size: usize) -> Self {
        let mut stages = Vec::new();
        let (mut twiddle_re, mut twiddle_im) = (Vec::new(), Vec::new());
        let mut remaining = size;
        let mut stride = 1;
        while remaining > 1 {
            let radix = [8, 4, 2, 3, 5]
                .into_iter()
                .find(|radix| remaining % radix == 0)
                .expect("taille de FFT factorisable en 2, 3 et 5");
            let span = remaining / radix;
            stages.push(Stage {
                radix,
                span,
                stride,
                twiddles: twiddle_re.len(),
            });
            for k in 1..radix {
                for p in 0..span {
                    let angle = -2.0 * PI * (p * k) as f64 / remaining as f64;
                    twiddle_re.push(angle.cos() as f32);
                    twiddle_im.push(angle.sin() as f32);
                }
            }
            remaining = span;
            stride *= radix;
        }
        Self {
            size,
            stages,
            twiddle_re,
            twiddle_im,
        }
    }

    /// Transforme `data` ; `scratch` sert de second tampon. Rend les plans du résultat.
    pub(crate) fn transform<'a>(
        &self,
        data: &'a mut SplitBuffer,
        scratch: &'a mut SplitBuffer,
    ) -> (&'a [f32], &'a [f32]) {
        self.run(&self.stages, data, scratch)
    }

    fn run<'a>(&self, stages: &[Stage], data: &'a mut SplitBuffer, scratch: &'a mut SplitBuffer) -> (&'a [f32], &'a [f32]) {
        let n = self.size;
        let (mut in_re, mut in_im) = (&mut data.re[..n], &mut data.im[..n]);
        let (mut out_re, mut out_im) = (&mut scratch.re[..n], &mut scratch.im[..n]);
        for stage in stages {
            let range = stage.twiddles..stage.twiddles + stage.span * (stage.radix - 1);
            let twiddles = (&self.twiddle_re[range.clone()], &self.twiddle_im[range]);
            let (x, y) = ((&*in_re, &*in_im), (&mut *out_re, &mut *out_im));
            match (stage.radix, stage.stride % 4 == 0) {
                (8, true) => radix8_wide(x, y, stage, twiddles),
                (8, false) => radix8_first(x, y, stage, twiddles),
                (4, true) => radix4_wide(x, y, stage, twiddles),
                (4, false) => radix4_first(x, y, stage, twiddles),
                (2, true) => radix2_wide(x, y, stage, twiddles),
                (2, false) => radix2(x, y, stage, twiddles),
                (3, _) => radix3(x, y, stage, twiddles),
                _ => radix5(x, y, stage, twiddles),
            }
            std::mem::swap(&mut in_re, &mut out_re);
            std::mem::swap(&mut in_im, &mut out_im);
        }
        (in_re, in_im)
    }
}

type Input<'a> = (&'a [f32], &'a [f32]);
type Output<'a> = (&'a mut [f32], &'a mut [f32]);

#[inline(always)]
fn rotate(re: f32, im: f32, wr: f32, wi: f32) -> (f32, f32) {
    (re * wr - im * wi, re * wi + im * wr)
}

/// Quatre flottants traités ensemble : opérations élément par élément, vectorisées.
#[derive(Clone, Copy)]
pub(crate) struct Lane(pub [f32; 4]);

impl Lane {
    #[inline(always)]
    pub(crate) fn load(slice: &[f32], at: usize) -> Self {
        let values = &slice[at..at + 4];
        Self([values[0], values[1], values[2], values[3]])
    }

    #[inline(always)]
    pub(crate) fn store(self, slice: &mut [f32], at: usize) {
        slice[at..at + 4].copy_from_slice(&self.0);
    }

    #[inline(always)]
    pub(crate) fn splat(value: f32) -> Self {
        Self([value; 4])
    }

    #[inline(always)]
    pub(crate) fn add(self, other: Self) -> Self {
        let (a, b) = (self.0, other.0);
        Self([a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]])
    }

    #[inline(always)]
    pub(crate) fn sub(self, other: Self) -> Self {
        let (a, b) = (self.0, other.0);
        Self([a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]])
    }

    #[inline(always)]
    pub(crate) fn mul(self, other: Self) -> Self {
        let (a, b) = (self.0, other.0);
        Self([a[0] * b[0], a[1] * b[1], a[2] * b[2], a[3] * b[3]])
    }
}

#[inline(always)]
pub(crate) fn rotate_lanes(re: Lane, im: Lane, wr: Lane, wi: Lane) -> (Lane, Lane) {
    (re.mul(wr).sub(im.mul(wi)), re.mul(wi).add(im.mul(wr)))
}

/// Papillon de base 4 sur quatre paquets : rend les quatre sorties avant rotation.
#[inline(always)]
fn butterfly4(x: [(Lane, Lane); 4]) -> [(Lane, Lane); 4] {
    let [(x0r, x0i), (x1r, x1i), (x2r, x2i), (x3r, x3i)] = x;
    let (t0r, t0i) = (x0r.add(x2r), x0i.add(x2i));
    let (t1r, t1i) = (x0r.sub(x2r), x0i.sub(x2i));
    let (t2r, t2i) = (x1r.add(x3r), x1i.add(x3i));
    // (x1 - x3) × (-i)
    let (t3r, t3i) = (x1i.sub(x3i), x3r.sub(x1r));
    [
        (t0r.add(t2r), t0i.add(t2i)),
        (t1r.add(t3r), t1i.add(t3i)),
        (t0r.sub(t2r), t0i.sub(t2i)),
        (t1r.sub(t3r), t1i.sub(t3i)),
    ]
}

/// Papillon de base 8 : deux papillons de base 4 sur les sommes et les différences pivotées
/// (décimation en fréquence). Rend les huit sorties avant rotation, dans l'ordre naturel.
#[inline(always)]
fn butterfly8(x: [(Lane, Lane); 8]) -> [(Lane, Lane); 8] {
    let half_sqrt2 = Lane::splat(std::f32::consts::FRAC_1_SQRT_2);
    let sum = |j: usize| (x[j].0.add(x[j + 4].0), x[j].1.add(x[j + 4].1));
    let difference = |j: usize| (x[j].0.sub(x[j + 4].0), x[j].1.sub(x[j + 4].1));
    let (d1, d2, d3) = (difference(1), difference(2), difference(3));
    // Rotations par W8^j = exp(-iπj/4) : (1 - i)/√2, -i, (-1 - i)/√2.
    let c1 = (d1.0.add(d1.1).mul(half_sqrt2), d1.1.sub(d1.0).mul(half_sqrt2));
    let c2 = (d2.1, Lane::splat(0.0).sub(d2.0));
    let c3 = (d3.1.sub(d3.0).mul(half_sqrt2), Lane::splat(0.0).sub(d3.0.add(d3.1)).mul(half_sqrt2));
    let [b0, b1, b2, b3] = butterfly4([sum(0), sum(1), sum(2), sum(3)]);
    let [o0, o1, o2, o3] = butterfly4([difference(0), c1, c2, c3]);
    [b0, o0, b1, o1, b2, o2, b3, o3]
}

/// Étages de base 8 dont les sous-suites comptent un multiple de quatre valeurs.
fn radix8_wide((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let (s, m) = (stage.stride, stage.span);
    let sm = s * m;
    for p in 0..m {
        let w: [(Lane, Lane); 7] = std::array::from_fn(|k| (Lane::splat(twr[k * m + p]), Lane::splat(twi[k * m + p])));
        let (input, output) = (s * p, 8 * s * p);
        for q in (0..s).step_by(4) {
            let i = input + q;
            let x = std::array::from_fn(|j| (Lane::load(xr, i + j * sm), Lane::load(xi, i + j * sm)));
            let outputs = butterfly8(x);
            let o = output + q;
            outputs[0].0.store(yr, o);
            outputs[0].1.store(yi, o);
            for (k, &(re, im)) in outputs.iter().enumerate().skip(1) {
                let (re, im) = rotate_lanes(re, im, w[k - 1].0, w[k - 1].1);
                re.store(yr, o + k * s);
                im.store(yi, o + k * s);
            }
        }
    }
}

/// Premier étage de base 8 (une valeur par sous-suite) : quatre papillons à la fois, sorties
/// entrelacées par huit.
fn radix8_first((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let (s, m) = (stage.stride, stage.span);
    let sm = s * m;
    let packed = if s == 1 { m - m % 4 } else { 0 };
    for p in (0..packed).step_by(4) {
        let x = std::array::from_fn(|j| (Lane::load(xr, p + j * m), Lane::load(xi, p + j * m)));
        let mut outputs = butterfly8(x);
        for (k, output) in outputs.iter_mut().enumerate().skip(1) {
            let (wr, wi) = (Lane::load(twr, (k - 1) * m + p), Lane::load(twi, (k - 1) * m + p));
            *output = rotate_lanes(output.0, output.1, wr, wi);
        }
        // Sortie du papillon p + l, puissance k : position 8(p + l) + k.
        let re: [f32; 32] = std::array::from_fn(|index| outputs[index % 8].0.0[index / 8]);
        let im: [f32; 32] = std::array::from_fn(|index| outputs[index % 8].1.0[index / 8]);
        yr[8 * p..8 * p + 32].copy_from_slice(&re);
        yi[8 * p..8 * p + 32].copy_from_slice(&im);
    }
    for q in 0..s {
        for p in packed..m {
            let i = q + s * p;
            let x = std::array::from_fn(|j| (Lane::splat(xr[i + j * sm]), Lane::splat(xi[i + j * sm])));
            let outputs = butterfly8(x);
            let o = q + 8 * s * p;
            for (k, (re, im)) in outputs.into_iter().enumerate() {
                let (mut re, mut im) = (re.0[0], im.0[0]);
                if k > 0 {
                    (re, im) = rotate(re, im, twr[(k - 1) * m + p], twi[(k - 1) * m + p]);
                }
                yr[o + k * s] = re;
                yi[o + k * s] = im;
            }
        }
    }
}

/// Étages de base 4 dont les sous-suites comptent un multiple de quatre valeurs.
fn radix4_wide((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let (s, m) = (stage.stride, stage.span);
    let sm = s * m;
    for p in 0..m {
        let w = [1, 2, 3].map(|k| (Lane::splat(twr[(k - 1) * m + p]), Lane::splat(twi[(k - 1) * m + p])));
        let (input, output) = (s * p, 4 * s * p);
        for q in (0..s).step_by(4) {
            let i = input + q;
            let x = [0, 1, 2, 3].map(|j| (Lane::load(xr, i + j * sm), Lane::load(xi, i + j * sm)));
            let [y0, y1, y2, y3] = butterfly4(x);
            let o = output + q;
            y0.0.store(yr, o);
            y0.1.store(yi, o);
            for (k, (re, im)) in [y1, y2, y3].into_iter().enumerate() {
                let (re, im) = rotate_lanes(re, im, w[k].0, w[k].1);
                re.store(yr, o + (k + 1) * s);
                im.store(yi, o + (k + 1) * s);
            }
        }
    }
}

/// Premier étage (une valeur par sous-suite) : quatre papillons consécutifs à la fois, entrées
/// et rotations contiguës, sorties entrelacées par quatre.
fn radix4_first((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let (s, m) = (stage.stride, stage.span);
    let sm = s * m;
    let packed = if s == 1 { m - m % 4 } else { 0 };
    for p in (0..packed).step_by(4) {
        let x = [0, 1, 2, 3].map(|j| (Lane::load(xr, p + j * m), Lane::load(xi, p + j * m)));
        let mut outputs = butterfly4(x);
        for (k, output) in outputs.iter_mut().enumerate().skip(1) {
            let (wr, wi) = (Lane::load(twr, (k - 1) * m + p), Lane::load(twi, (k - 1) * m + p));
            *output = rotate_lanes(output.0, output.1, wr, wi);
        }
        // Sortie du papillon p + l, puissance k : position 4(p + l) + k.
        let re: [f32; 16] = std::array::from_fn(|index| outputs[index % 4].0.0[index / 4]);
        let im: [f32; 16] = std::array::from_fn(|index| outputs[index % 4].1.0[index / 4]);
        yr[4 * p..4 * p + 16].copy_from_slice(&re);
        yi[4 * p..4 * p + 16].copy_from_slice(&im);
    }
    // Reste, et cas général sans paquets (sous-suites non multiples de quatre).
    for q in 0..s {
        for p in packed..m {
            let i = q + s * p;
            let x = [0, 1, 2, 3].map(|j| (Lane::splat(xr[i + j * sm]), Lane::splat(xi[i + j * sm])));
            let outputs = butterfly4(x);
            let o = q + 4 * s * p;
            for (k, (re, im)) in outputs.into_iter().enumerate() {
                let (mut re, mut im) = (re.0[0], im.0[0]);
                if k > 0 {
                    (re, im) = rotate(re, im, twr[(k - 1) * m + p], twi[(k - 1) * m + p]);
                }
                yr[o + k * s] = re;
                yi[o + k * s] = im;
            }
        }
    }
}

fn radix2_wide((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let (s, m) = (stage.stride, stage.span);
    let sm = s * m;
    for p in 0..m {
        let (wr, wi) = (Lane::splat(twr[p]), Lane::splat(twi[p]));
        for q in (0..s).step_by(4) {
            let i = s * p + q;
            let (a0r, a0i) = (Lane::load(xr, i), Lane::load(xi, i));
            let (a1r, a1i) = (Lane::load(xr, i + sm), Lane::load(xi, i + sm));
            let o = 2 * s * p + q;
            a0r.add(a1r).store(yr, o);
            a0i.add(a1i).store(yi, o);
            let (re, im) = rotate_lanes(a0r.sub(a1r), a0i.sub(a1i), wr, wi);
            re.store(yr, o + s);
            im.store(yi, o + s);
        }
    }
}

fn radix2((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let (s, m) = (stage.stride, stage.span);
    for p in 0..m {
        for q in 0..s {
            let (i, o) = (q + s * p, q + 2 * s * p);
            let (a0r, a0i, a1r, a1i) = (xr[i], xi[i], xr[i + s * m], xi[i + s * m]);
            yr[o] = a0r + a1r;
            yi[o] = a0i + a1i;
            (yr[o + s], yi[o + s]) = rotate(a0r - a1r, a0i - a1i, twr[p], twi[p]);
        }
    }
}

fn radix3((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    const HALF_SQRT3: f32 = 0.866_025_4;
    let (s, m) = (stage.stride, stage.span);
    for p in 0..m {
        let (w1, w2) = ((twr[p], twi[p]), (twr[m + p], twi[m + p]));
        for q in 0..s {
            let i = q + s * p;
            let (a0r, a0i) = (xr[i], xi[i]);
            let (a1r, a1i) = (xr[i + s * m], xi[i + s * m]);
            let (a2r, a2i) = (xr[i + 2 * s * m], xi[i + 2 * s * m]);
            let (sr, si) = (a1r + a2r, a1i + a2i);
            let (br, bi) = (a0r - 0.5 * sr, a0i - 0.5 * si);
            // (a1 - a2) × (-i) × √3/2
            let (rr, ri) = ((a1i - a2i) * HALF_SQRT3, (a2r - a1r) * HALF_SQRT3);
            let o = q + 3 * s * p;
            yr[o] = a0r + sr;
            yi[o] = a0i + si;
            (yr[o + s], yi[o + s]) = rotate(br + rr, bi + ri, w1.0, w1.1);
            (yr[o + 2 * s], yi[o + 2 * s]) = rotate(br - rr, bi - ri, w2.0, w2.1);
        }
    }
}

fn radix5((xr, xi): Input<'_>, (yr, yi): Output<'_>, stage: &Stage, (twr, twi): Input<'_>) {
    let c1 = (2.0 * PI / 5.0).cos() as f32;
    let c2 = (4.0 * PI / 5.0).cos() as f32;
    let s1 = (2.0 * PI / 5.0).sin() as f32;
    let s2 = (4.0 * PI / 5.0).sin() as f32;
    let (s, m) = (stage.stride, stage.span);
    for p in 0..m {
        let w: [(f32, f32); 4] = std::array::from_fn(|k| (twr[k * m + p], twi[k * m + p]));
        for q in 0..s {
            let i = q + s * p;
            let a: [(f32, f32); 5] = std::array::from_fn(|j| (xr[i + j * s * m], xi[i + j * s * m]));
            let (a0r, a0i) = a[0];
            let (t1r, t1i) = (a[1].0 + a[4].0, a[1].1 + a[4].1);
            let (t2r, t2i) = (a[2].0 + a[3].0, a[2].1 + a[3].1);
            let (t3r, t3i) = (a[1].0 - a[4].0, a[1].1 - a[4].1);
            let (t4r, t4i) = (a[2].0 - a[3].0, a[2].1 - a[3].1);
            let (b1r, b1i) = (a0r + c1 * t1r + c2 * t2r, a0i + c1 * t1i + c2 * t2i);
            let (b2r, b2i) = (a0r + c2 * t1r + c1 * t2r, a0i + c2 * t1i + c1 * t2i);
            // e × (-i) : (re, im) → (im, -re)
            let (e1r, e1i) = (s1 * t3i + s2 * t4i, -(s1 * t3r + s2 * t4r));
            let (e2r, e2i) = (s2 * t3i - s1 * t4i, -(s2 * t3r - s1 * t4r));
            let o = q + 5 * s * p;
            yr[o] = a0r + t1r + t2r;
            yi[o] = a0i + t1i + t2i;
            (yr[o + s], yi[o + s]) = rotate(b1r + e1r, b1i + e1i, w[0].0, w[0].1);
            (yr[o + 2 * s], yi[o + 2 * s]) = rotate(b2r + e2r, b2i + e2i, w[1].0, w[1].1);
            (yr[o + 3 * s], yi[o + 3 * s]) = rotate(b2r - e2r, b2i - e2i, w[2].0, w[2].1);
            (yr[o + 4 * s], yi[o + 4 * s]) = rotate(b1r - e1r, b1i - e1i, w[3].0, w[3].1);
        }
    }
}
