use super::*;

#[test]
fn fast_dct_iv_matches_its_definition() {
    let tables = &*TABLES;
    let input: [f32; SIZE] = std::array::from_fn(|k| ((k * 37 + 11) % 19) as f32 - 9.0);
    let fast = dct_iv(tables, &input);
    for (n, &value) in fast.iter().enumerate() {
        let expected: f64 = (0..SIZE)
            .map(|k| {
                let angle = std::f64::consts::PI / 64.0 * (n as f64 + 0.5) * (k as f64 + 0.5);
                f64::from(input[k]) * angle.cos()
            })
            .sum();
        assert!((f64::from(value) - expected).abs() < 1e-3, "n {n}");
    }
}

#[test]
fn transform_is_minus_the_centre_of_an_imdct_with_signed_inputs() {
    // Y[n] = −Σ_k s(k)·x[k]·cos(π/64·(n + 64,5)(k + ½)), s(k) = −1 si (k − 1) & 2.
    let input: [i32; 64] = std::array::from_fn(|k| ((k as i32 * 7919) % 2001) - 1000);
    let mut synthesis = Qmf64Synthesis::new();
    let mut output = [0.0f32; 64];
    synthesis.synthesize(&input, &mut output);
    for n in 0..64 {
        let expected: f64 = (0..64)
            .map(|k| {
                let sign = if (k as i32 - 1) & 2 != 0 { -1.0 } else { 1.0 };
                let angle = std::f64::consts::PI / 64.0 * (n as f64 + 64.5) * (k as f64 + 0.5);
                -sign * f64::from(input[k]) * angle.cos()
            })
            .sum();
        assert!(
            (f64::from(synthesis.history[0][n]) - expected).abs() < 0.05,
            "n {n}"
        );
    }
}

/// Mesure du banc seul : `cargo test --release bench_qmf64 -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_qmf64() {
    let mut synthesis = Qmf64Synthesis::new();
    let mut input = [Quad::default(); 64];
    let mut output = [[0.0f32; 64]; 4];
    let started = std::time::Instant::now();
    let mut sum = 0.0f32;
    for group in 0..250_000 {
        input[group % 64].0[group % 4] = (group % 101) as f32 - 50.0;
        synthesis.synthesize4(&input, &mut output);
        sum += output[group % 4][group % 64];
    }
    eprintln!("1 M instants en {:.2?} ({sum})", started.elapsed());
}

#[test]
fn four_instants_match_four_single_instants() {
    let mut single = Qmf64Synthesis::new();
    let mut grouped = Qmf64Synthesis::new();
    let mut expected = [[0.0f32; 64]; 4];
    let mut output = [[0.0f32; 64]; 4];
    for group in 0..40 {
        let instants: [[i32; 64]; 4] = std::array::from_fn(|lane| {
            std::array::from_fn(|k| (((group * 4 + lane) * 131 + k * 7919) % 4001) as i32 - 2000)
        });
        for (lane, instant) in instants.iter().enumerate() {
            single.synthesize(instant, &mut expected[lane]);
        }
        let input: [Quad; 64] =
            std::array::from_fn(|k| Quad(std::array::from_fn(|lane| instants[lane][k] as f32)));
        grouped.synthesize4(&input, &mut output);
        // Calcul identique, au bit près.
        assert_eq!(output, expected, "groupe {group}");
    }
}
