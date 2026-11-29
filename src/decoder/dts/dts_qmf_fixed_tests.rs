use super::*;

/// La DCT entière réalise ¼·DCT-IV (32 points) et ¼√2·DCT-IV (64 points), sorties
/// Y[i] = X[i] − X[N−1−i] et Y[N/2+i] = X[i] + X[N−1−i], à l'arrondi près.
fn check_dct(size: usize, scale: f64, transform: impl Fn(&[i32], &mut [i32])) {
    let amplitude = 1 << 20;
    for k in 0..size {
        let mut input = vec![0i32; size];
        input[k] = amplitude;
        let mut output = vec![0i32; size];
        transform(&input, &mut output);
        let x = |n: usize| {
            let angle =
                std::f64::consts::PI * ((2 * k + 1) * (2 * n + 1)) as f64 / (4 * size) as f64;
            scale * f64::from(amplitude) * angle.cos()
        };
        for i in 0..size / 2 {
            let low = x(i) - x(size - 1 - i);
            let high = x(i) + x(size - 1 - i);
            assert!(
                (f64::from(output[i]) - low).abs() < 16.0,
                "{size} k {k} i {i}"
            );
            assert!(
                (f64::from(output[size / 2 + i]) - high).abs() < 16.0,
                "{size} k {k} i {i}"
            );
        }
    }
}

#[test]
fn integer_dct_computes_the_scaled_dct_iv() {
    check_dct(32, 0.25, |input, output| {
        imdct_half_32(input.try_into().unwrap(), output)
    });
    check_dct(64, 0.25 / std::f64::consts::SQRT_2, |input, output| {
        imdct_half_64(input.try_into().unwrap(), output)
    });
}

#[test]
fn fixed_synthesis_follows_the_normative_filter_bank() {
    // Banc flottant de la norme (C.3.6) : X = ¼·DCT-IV, U = X[i] − X[31−i],
    // V = −X[i] − X[31−i], y[i] = Σ c[64m+i]·U(t−2m) + c[64m+32+i]·V(t−1−2m), gain 128√2.
    use super::super::dts_qmf_tables::QMF_PERFECT;
    let mut seed = 1u32;
    let mut random = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 8) as i32 % 200_000
    };
    let mut fixed = FixedSynthesis::new();
    let mut history_u: Vec<[f64; 32]> = Vec::new();
    let mut history_v: Vec<[f64; 32]> = Vec::new();
    let (mut signal, mut error) = (0.0, 0.0);
    for time in 0..40 {
        let input: [i32; 32] = std::array::from_fn(|_| random());
        let mut output = [0i32; 32];
        fixed.synthesize32(true, &input, &mut output);
        let x: [f64; 32] = std::array::from_fn(|n| {
            0.25 * (0..32)
                .map(|k| {
                    let angle = std::f64::consts::PI * ((2 * k + 1) * (2 * n + 1)) as f64 / 128.0;
                    f64::from(input[k]) * angle.cos()
                })
                .sum::<f64>()
        });
        history_u.insert(0, std::array::from_fn(|i| x[i] - x[31 - i]));
        history_v.insert(0, std::array::from_fn(|i| -x[i] - x[31 - i]));
        history_u.truncate(16);
        history_v.truncate(16);
        if time < 20 {
            continue;
        }
        for (i, &value) in output.iter().enumerate() {
            let mut expected = 0.0;
            for m in 0..8 {
                expected += f64::from(QMF_PERFECT[64 * m + i]) * history_u[2 * m][i]
                    + f64::from(QMF_PERFECT[64 * m + 32 + i]) * history_v[2 * m + 1][i];
            }
            expected *= 128.0 * std::f64::consts::SQRT_2;
            signal += expected * expected;
            error += (f64::from(value) - expected).powi(2);
        }
    }
    assert!(10.0 * (signal / error).log10() > 100.0);
}

#[test]
fn upsamples_the_lfe_in_place() {
    let mut buffer = [0, 0, 0, 0, 8_388_607 / 2, 0, 1000, 1000];
    let mut history = 0;
    upsample_lfe_x96_fixed(&mut buffer, &mut history);
    assert_eq!(history, 1000);
    // Premier échantillon : ¼ du nouveau, ¾ de l'historique nul.
    assert_eq!(buffer[0], norm(2_097_471 * (8_388_607 / 2), 23));
    assert_eq!(buffer[7], 1000);
}
