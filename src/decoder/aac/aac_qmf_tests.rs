use super::*;

fn signal(length: usize, seed: u64) -> Vec<f32> {
    let mut state = seed;
    (0..length)
        .map(|_| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) as f64 / f64::from(1u32 << 31) - 0.5) as f32
        })
        .collect()
}

/// Analyse directe de la norme (4.6.18.4.1), en double précision.
fn direct_analysis(input: &[f32], slots: usize) -> Vec<[[f64; 2]; 32]> {
    let mut x = vec![0.0f64; 320];
    let mut rows = Vec::new();
    for slot in 0..slots {
        x.copy_within(0..288, 32);
        for n in 0..32 {
            x[31 - n] = f64::from(input[32 * slot + n]) * 32768.0;
        }
        let u: Vec<f64> = (0..64)
            .map(|n| (0..5).map(|j| x[n + 64 * j] * f64::from(QMF_WINDOW[2 * (n + 64 * j)])).sum())
            .collect();
        rows.push(std::array::from_fn(|k| {
            let mut sum = [0.0, 0.0];
            for (n, value) in u.iter().enumerate() {
                let angle = PI * (k as f64 + 0.5) * (2.0 * n as f64 - 0.5) / 64.0;
                sum[0] += 2.0 * value * angle.cos();
                sum[1] += 2.0 * value * angle.sin();
            }
            sum
        }));
    }
    rows
}

/// Synthèse directe à 64 bandes (4.6.18.4.2), en double précision.
fn direct_synthesis(rows: &[[Complex; 64]]) -> Vec<f64> {
    let mut v = vec![0.0f64; 1280];
    let mut output = Vec::new();
    for row in rows {
        v.copy_within(0..1152, 128);
        for n in 0..128 {
            v[n] = (0..64)
                .map(|k| {
                    let angle = PI * (k as f64 + 0.5) * (2.0 * n as f64 - 255.0) / 128.0;
                    (f64::from(row[k][0]) * angle.cos() - f64::from(row[k][1]) * angle.sin()) / 64.0
                })
                .sum::<f64>()
                / 32768.0;
        }
        for k in 0..64 {
            let mut sum = 0.0;
            for n in 0..5 {
                sum += v[256 * n + k] * f64::from(QMF_WINDOW[128 * n + k]);
                sum += v[256 * n + 192 + k] * f64::from(QMF_WINDOW[128 * n + 64 + k]);
            }
            output.push(sum);
        }
    }
    output
}

#[test]
fn analysis_matches_the_direct_formula() {
    let input = signal(3 * 1024, 7);
    let mut bank = QmfAnalysis::new();
    let mut work = QmfWork::new();
    let mut fast = vec![[[0.0f32; 2]; 32]; 96];
    for frame in 0..3 {
        bank.analyse(&input[frame * 1024..(frame + 1) * 1024], &mut fast[frame * 32..(frame + 1) * 32], &mut work);
    }
    let direct = direct_analysis(&input, 96);
    let mut error = 0.0f64;
    let mut energy = 0.0f64;
    for (fast_row, direct_row) in fast.iter().zip(&direct) {
        for (a, b) in fast_row.iter().zip(direct_row) {
            error += (f64::from(a[0]) - b[0]).powi(2) + (f64::from(a[1]) - b[1]).powi(2);
            energy += b[0] * b[0] + b[1] * b[1];
        }
    }
    assert!(10.0 * (energy / error).log10() > 120.0, "SNR {}", 10.0 * (energy / error).log10());
}

#[test]
fn synthesis_matches_the_direct_formula() {
    let values = signal(40 * 128, 11);
    let rows: Vec<[Complex; 64]> = (0..40)
        .map(|slot| std::array::from_fn(|k| [values[slot * 128 + 2 * k] * 3e4, values[slot * 128 + 2 * k + 1] * 3e4]))
        .collect();
    let mut bank = QmfSynthesis::new(64);
    let mut work = QmfWork::new();
    let mut fast = vec![0.0f32; 40 * 64];
    bank.synthesize(&rows[..17], &mut fast[..17 * 64], &mut work);
    bank.synthesize(&rows[17..], &mut fast[17 * 64..], &mut work);
    let direct = direct_synthesis(&rows);
    let error: f64 = fast.iter().zip(&direct).map(|(a, b)| (f64::from(*a) - b).powi(2)).sum();
    let energy: f64 = direct.iter().map(|b| b * b).sum();
    assert!(10.0 * (energy / error).log10() > 120.0, "SNR {}", 10.0 * (energy / error).log10());
}

/// Ajuste `output[skip..]` sur une sinusoïde de pulsation `omega` (phase libre) : rend
/// (amplitude, SNR du résidu).
fn sine_fit(output: &[f32], omega: f64, skip: usize) -> (f64, f64) {
    let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (n, &value) in output.iter().enumerate().skip(skip) {
        let (s, c) = (omega * n as f64).sin_cos();
        let y = f64::from(value);
        ss += s * s;
        cc += c * c;
        sc += s * c;
        ys += y * s;
        yc += y * c;
    }
    let det = ss * cc - sc * sc;
    let a = (ys * cc - yc * sc) / det;
    let b = (yc * ss - ys * sc) / det;
    let (mut error, mut energy) = (0.0, 0.0);
    for (n, &value) in output.iter().enumerate().skip(skip) {
        let (s, c) = (omega * n as f64).sin_cos();
        let fitted = a * s + b * c;
        error += (f64::from(value) - fitted).powi(2);
        energy += fitted * fitted;
    }
    ((a * a + b * b).sqrt(), 10.0 * (energy / error).log10())
}

/// Analyse puis synthèse sans bande haute : sur-échantillonnage d'ordre 2 de gain unité.
#[test]
fn analysis_then_synthesis_upsamples_with_unit_gain() {
    let frequency = 0.013;
    let input: Vec<f32> = (0..4096).map(|n| (0.5 * (2.0 * PI * frequency * n as f64).sin()) as f32).collect();
    let mut analysis = QmfAnalysis::new();
    let mut synthesis = QmfSynthesis::new(64);
    let mut work = QmfWork::new();
    let mut rows = vec![[[0.0f32; 2]; 32]; 32];
    let mut wide = vec![[[0.0f32; 2]; 64]; 32];
    let mut output = vec![0.0f32; 8192];
    for frame in 0..4 {
        analysis.analyse(&input[frame * 1024..(frame + 1) * 1024], &mut rows, &mut work);
        for (target, source) in wide.iter_mut().zip(&rows) {
            target[..32].copy_from_slice(source);
        }
        synthesis.synthesize(&wide, &mut output[frame * 2048..(frame + 1) * 2048], &mut work);
    }
    let (amplitude, snr) = sine_fit(&output, PI * frequency, 2048);
    assert!((amplitude - 0.5).abs() < 1e-3 && snr > 70.0, "amplitude {amplitude}, SNR {snr}");
}

/// Analyse puis synthèse sous-échantillonnée : reconstruction à la fréquence du cœur.
#[test]
fn downsampled_synthesis_reconstructs_the_core() {
    let frequency = 0.031;
    let input: Vec<f32> = (0..4096).map(|n| (0.5 * (2.0 * PI * frequency * n as f64).sin()) as f32).collect();
    let mut analysis = QmfAnalysis::new();
    let mut synthesis = QmfSynthesis::new(32);
    let mut work = QmfWork::new();
    let mut rows = vec![[[0.0f32; 2]; 32]; 32];
    let mut wide = vec![[[0.0f32; 2]; 64]; 32];
    let mut output = vec![0.0f32; 4096];
    for frame in 0..4 {
        analysis.analyse(&input[frame * 1024..(frame + 1) * 1024], &mut rows, &mut work);
        for (target, source) in wide.iter_mut().zip(&rows) {
            target[..32].copy_from_slice(source);
        }
        synthesis.synthesize(&wide, &mut output[frame * 1024..(frame + 1) * 1024], &mut work);
    }
    let (amplitude, snr) = sine_fit(&output, 2.0 * PI * frequency, 1024);
    assert!((amplitude - 0.5).abs() < 1e-3 && snr > 70.0, "amplitude {amplitude}, SNR {snr}");
}

#[test]
#[ignore]
fn bench_qmf() {
    let input = signal(1024, 3);
    let mut analysis = QmfAnalysis::new();
    let mut synthesis = QmfSynthesis::new(64);
    let mut work = QmfWork::new();
    let mut rows = vec![[[0.0f32; 2]; 32]; 32];
    let wide = vec![[[0.1f32; 2]; 64]; 32];
    let mut output = vec![0.0f32; 2048];
    let mut best = (f64::MAX, f64::MAX);
    for _ in 0..30 {
        let started = std::time::Instant::now();
        for _ in 0..200 { analysis.analyse(&input, &mut rows, &mut work); }
        best.0 = best.0.min(started.elapsed().as_secs_f64() / 200.0);
        let started = std::time::Instant::now();
        for _ in 0..200 { synthesis.synthesize(&wide, &mut output, &mut work); }
        best.1 = best.1.min(started.elapsed().as_secs_f64() / 200.0);
    }
    eprintln!("analyse : {:.2} µs/trame, synthèse : {:.2} µs/trame", best.0 * 1e6, best.1 * 1e6);
}

