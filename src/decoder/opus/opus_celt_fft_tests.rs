use super::*;

#[test]
fn matches_a_direct_dft_for_all_celt_sizes() {
    for size in [60, 120, 240, 480] {
        let fft = CeltFft::new(size);
        let input: Vec<Complex> = (0..size)
            .map(|i| Complex { re: ((i * 7 % 13) as f32 - 6.0) / 7.0, im: ((i * 3 % 11) as f32 - 5.0) / 9.0 })
            .collect();
        let mut data = vec![Complex::default(); size];
        for (i, &value) in input.iter().enumerate() {
            data[fft.bitrev(i)] = value;
        }
        fft.transform(&mut data);
        for (k, value) in data.iter().enumerate() {
            let (mut re, mut im) = (0f64, 0f64);
            for (n, x) in input.iter().enumerate() {
                let phase = -2.0 * std::f64::consts::PI * (k * n % size) as f64 / size as f64;
                re += f64::from(x.re) * phase.cos() - f64::from(x.im) * phase.sin();
                im += f64::from(x.re) * phase.sin() + f64::from(x.im) * phase.cos();
            }
            assert!(
                (f64::from(value.re) - re).abs() < 1e-3 && (f64::from(value.im) - im).abs() < 1e-3,
                "taille {size}, raie {k}"
            );
        }
    }
}

#[test]
fn bit_reversal_is_a_permutation() {
    for size in [60, 120, 240, 480] {
        let fft = CeltFft::new(size);
        let mut seen = vec![false; size];
        for i in 0..size {
            assert!(!std::mem::replace(&mut seen[fft.bitrev(i)], true));
        }
    }
}
