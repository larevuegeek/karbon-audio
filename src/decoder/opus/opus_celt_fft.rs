//! FFT complexe à radix mixtes (2, 3, 4, 5) des tailles CELT : 480, 240, 120 et 60 points.
//! Décimation temporelle : l'entrée est rangée dans l'ordre des chiffres inversés, puis les
//! étages sont appliqués en place. Facteurs dans l'ordre 5, 3, 2, 4, 4 (radix 4 en dernier).

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Complex {
    pub re: f32,
    pub im: f32,
}

impl Complex {
    #[inline(always)]
    fn mul(self, other: Complex) -> Complex {
        Complex { re: self.re * other.re - self.im * other.im, im: self.re * other.im + self.im * other.re }
    }

    #[inline(always)]
    fn add(self, other: Complex) -> Complex {
        Complex { re: self.re + other.re, im: self.im + other.im }
    }

    #[inline(always)]
    fn sub(self, other: Complex) -> Complex {
        Complex { re: self.re - other.re, im: self.im - other.im }
    }
}

pub(crate) struct CeltFft {
    size: usize,
    /// (radix, longueur restante) par étage.
    factors: Vec<(usize, usize)>,
    /// `e^{-2iπk/n}`.
    twiddles: Vec<Complex>,
    /// Position de sortie de chaque échantillon d'entrée.
    bitrev: Vec<u16>,
}

impl CeltFft {
    pub(crate) fn new(size: usize) -> Self {
        let mut factors = Vec::new();
        let mut remaining = size;
        let mut radix = 4;
        while remaining > 1 {
            while remaining % radix != 0 {
                radix = match radix {
                    4 => 2,
                    2 => 3,
                    _ => radix + 2,
                };
                if radix * radix > remaining {
                    radix = remaining;
                }
            }
            remaining /= radix;
            factors.push(radix);
        }
        // Radix 4 en dernier, comme la référence actuelle (meilleur comportement du bruit).
        factors.reverse();
        let mut stages = Vec::with_capacity(factors.len());
        let mut length = size;
        for &radix in &factors {
            length /= radix;
            stages.push((radix, length));
        }
        let twiddles = (0..size)
            .map(|k| {
                let phase = -2.0 * std::f64::consts::PI * k as f64 / size as f64;
                Complex { re: phase.cos() as f32, im: phase.sin() as f32 }
            })
            .collect();
        let mut bitrev = vec![0u16; size];
        fill_bitrev(&mut bitrev, 0, 0, 1, &stages);
        Self { size, factors: stages, twiddles, bitrev }
    }

    /// Position, après permutation, de l'échantillon d'entrée `index`.
    #[inline(always)]
    pub(crate) fn bitrev(&self, index: usize) -> usize {
        usize::from(self.bitrev[index])
    }

    /// FFT directe non normalisée, en place, d'une entrée déjà permutée (`bitrev`).
    pub(crate) fn transform(&self, data: &mut [Complex]) {
        let data = &mut data[..self.size];
        let mut strides = [1usize; 8];
        for (level, &(radix, _)) in self.factors.iter().enumerate() {
            strides[level + 1] = strides[level] * radix;
        }
        for level in (0..self.factors.len()).rev() {
            let (radix, length) = self.factors[level];
            let stride = strides[level];
            match radix {
                2 => self.butterfly2(data, stride, length),
                3 => self.butterfly3(data, stride, length),
                4 => self.butterfly4(data, stride, length),
                _ => self.butterfly5(data, stride, length),
            }
        }
    }

    fn butterfly2(&self, data: &mut [Complex], stride: usize, m: usize) {
        for group in data.chunks_exact_mut(2 * m) {
            let (low, high) = group.split_at_mut(m);
            for u in 0..m {
                let t = high[u].mul(self.twiddles[u * stride]);
                high[u] = low[u].sub(t);
                low[u] = low[u].add(t);
            }
        }
    }

    fn butterfly3(&self, data: &mut [Complex], stride: usize, m: usize) {
        let epi3 = self.twiddles[stride * m];
        for group in data.chunks_exact_mut(3 * m) {
            for u in 0..m {
                let f0 = group[u];
                let s1 = group[u + m].mul(self.twiddles[u * stride]);
                let s2 = group[u + 2 * m].mul(self.twiddles[2 * u * stride]);
                let s3 = s1.add(s2);
                let s0 = s1.sub(s2);
                let mut f1 = Complex { re: f0.re - 0.5 * s3.re, im: f0.im - 0.5 * s3.im };
                let s0 = Complex { re: s0.re * epi3.im, im: s0.im * epi3.im };
                group[u] = f0.add(s3);
                group[u + 2 * m] = Complex { re: f1.re + s0.im, im: f1.im - s0.re };
                f1.re -= s0.im;
                f1.im += s0.re;
                group[u + m] = f1;
            }
        }
    }

    fn butterfly4(&self, data: &mut [Complex], stride: usize, m: usize) {
        for group in data.chunks_exact_mut(4 * m) {
            for u in 0..m {
                let f0 = group[u];
                let s0 = group[u + m].mul(self.twiddles[u * stride]);
                let s1 = group[u + 2 * m].mul(self.twiddles[2 * u * stride]);
                let s2 = group[u + 3 * m].mul(self.twiddles[3 * u * stride]);
                let s5 = f0.sub(s1);
                let f0 = f0.add(s1);
                let s3 = s0.add(s2);
                let s4 = s0.sub(s2);
                group[u + 2 * m] = f0.sub(s3);
                group[u] = f0.add(s3);
                group[u + m] = Complex { re: s5.re + s4.im, im: s5.im - s4.re };
                group[u + 3 * m] = Complex { re: s5.re - s4.im, im: s5.im + s4.re };
            }
        }
    }

    fn butterfly5(&self, data: &mut [Complex], stride: usize, m: usize) {
        let ya = self.twiddles[stride * m];
        let yb = self.twiddles[2 * stride * m];
        for group in data.chunks_exact_mut(5 * m) {
            for u in 0..m {
                let s0 = group[u];
                let s1 = group[u + m].mul(self.twiddles[u * stride]);
                let s2 = group[u + 2 * m].mul(self.twiddles[2 * u * stride]);
                let s3 = group[u + 3 * m].mul(self.twiddles[3 * u * stride]);
                let s4 = group[u + 4 * m].mul(self.twiddles[4 * u * stride]);
                let s7 = s1.add(s4);
                let s10 = s1.sub(s4);
                let s8 = s2.add(s3);
                let s9 = s2.sub(s3);
                group[u] = Complex { re: s0.re + (s7.re + s8.re), im: s0.im + (s7.im + s8.im) };
                let s5 =
                    Complex { re: s0.re + s7.re * ya.re + s8.re * yb.re, im: s0.im + s7.im * ya.re + s8.im * yb.re };
                let s6 = Complex { re: s10.im * ya.im + s9.im * yb.im, im: -(s10.re * ya.im) - s9.re * yb.im };
                group[u + m] = s5.sub(s6);
                group[u + 4 * m] = s5.add(s6);
                let s11 =
                    Complex { re: s0.re + s7.re * yb.re + s8.re * ya.re, im: s0.im + s7.im * yb.re + s8.im * ya.re };
                let s12 = Complex { re: -(s10.im * yb.im) + s9.im * ya.im, im: s10.re * yb.im - s9.re * ya.im };
                group[u + 2 * m] = s11.add(s12);
                group[u + 3 * m] = s11.sub(s12);
            }
        }
    }
}

/// Table de permutation : récursion de la décomposition (sous-FFT décimées).
fn fill_bitrev(table: &mut [u16], output: usize, input: usize, stride: usize, stages: &[(usize, usize)]) {
    let (radix, length) = stages[0];
    let mut output = output;
    let mut input = input;
    for _ in 0..radix {
        if length == 1 {
            table[input] = output as u16;
            output += 1;
        } else {
            fill_bitrev(table, output, input, stride * radix, &stages[1..]);
            output += length;
        }
        input += stride;
    }
}

#[cfg(test)]
#[path = "opus_celt_fft_tests.rs"]
mod tests;
