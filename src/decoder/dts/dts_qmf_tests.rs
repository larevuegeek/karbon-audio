use super::*;

/// Mesure du banc seul : `cargo test --release bench_qmf -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_qmf() {
    let mut qmf = QmfSynthesis::new();
    let mut input = [Quad::default(); 32];
    let mut output = [[0.0f32; 32]; 4];
    let started = std::time::Instant::now();
    let mut sum = 0.0f32;
    for group in 0..250_000 {
        input[group % 32].0[group % 4] = (group % 101) as f32 - 50.0;
        qmf.synthesize4(&input, &mut output);
        sum += output[group % 4][group % 32];
    }
    eprintln!("1 M instants en {:.2?} ({sum})", started.elapsed());
}

#[test]
fn fast_dct_iv_matches_the_definition_in_scalar_and_vector_forms() {
    let tables = &*TABLES;
    let input: [f32; 32] = std::array::from_fn(|k| ((k * 37 + 11) % 23) as f32 - 11.0);
    let fast = dct_iv(tables, &input);
    let quads: [Quad; 32] =
        std::array::from_fn(|k| Quad([input[k], -input[k], 0.0, 2.0 * input[k]]));
    let fast4 = dct_iv(tables, &quads);
    for (n, &value) in fast.iter().enumerate() {
        let direct: f64 = (0..32)
            .map(|k| {
                let angle = ((2 * k + 1) * (2 * n + 1)) as f64 * std::f64::consts::PI / 128.0;
                0.25 * f64::from(input[k]) * angle.cos()
            })
            .sum();
        assert!(
            (f64::from(value) - direct).abs() < 1e-4,
            "{n} : {value} / {direct}"
        );
        assert_eq!(fast4[n].0, [value, -value, 0.0, 2.0 * value]);
    }
}

#[test]
fn reconstructs_a_lone_subband_within_its_frequency_range() {
    // Bande 3 seule : à 48 kHz, chaque bande couvre 750 Hz, la bande 3 de 2250 à 3000 Hz.
    let mut qmf = QmfSynthesis::new();
    let mut input = [Quad::default(); 32];
    let mut output = vec![[0.0f32; 32]; 64];
    for (group, chunk) in output.chunks_exact_mut(4).enumerate() {
        input[3] = Quad(std::array::from_fn(|lane| {
            1000.0 * (0.7 * (group * 4 + lane) as f32).sin()
        }));
        qmf.synthesize4(&input, chunk);
    }
    let samples: Vec<f32> = output.concat()[1024..].to_vec();
    let energy = |frequency: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (index, &value) in samples.iter().enumerate() {
            let phase = 2.0 * std::f64::consts::PI * frequency * index as f64 / 48_000.0;
            re += f64::from(value) * phase.cos();
            im += f64::from(value) * phase.sin();
        }
        re * re + im * im
    };
    let peak = (0..240)
        .map(|step| step as f64 * 100.0)
        .max_by(|a, b| energy(*a).total_cmp(&energy(*b)))
        .unwrap();
    assert!((2250.0..=3000.0).contains(&peak), "{peak}");
}

#[test]
fn interpolates_a_constant_lfe_to_a_constant() {
    let decimated = [1000.0f32; LFE_HISTORY + 16];
    for factor in [64, 128] {
        let mut output = vec![0.0f32; 16 * factor];
        interpolate_lfe(&decimated, factor, &mut output);
        let first = output[0];
        assert!(first.abs() > 0.0);
        assert!(
            output
                .iter()
                .all(|value| (value - first).abs() < 1e-3 * first.abs())
        );
    }
}
