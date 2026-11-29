use super::super::mpeg_audio_dct32::dct32;
use super::*;
use std::f64::consts::PI;

/// Valeurs pseudo-aléatoires reproductibles dans [−1, 1].
fn noise(count: usize, seed: u32) -> Vec<f32> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1u32 << 23) as f32 - 1.0
        })
        .collect()
}

#[test]
fn unrolled_dct_matches_the_definition() {
    let input: [f32; 32] = noise(32, 7).try_into().unwrap();
    let output = dct32(&input);
    for (k, &value) in output.iter().enumerate() {
        let expected: f64 = input
            .iter()
            .enumerate()
            .map(|(n, &x)| f64::from(x) * (PI * (2 * n + 1) as f64 * k as f64 / 64.0).cos())
            .sum();
        assert!(
            (f64::from(value) - expected).abs() < 1e-4,
            "X[{k}] = {value}, attendu {expected}"
        );
    }
}

/// Banc polyphase tel que décrit par la norme (matrice N, file V de 1024, vecteur U, fenêtre D).
struct Reference {
    v: Vec<f64>,
}

impl Reference {
    fn step(&mut self, s: &[f64; 32]) -> [f64; 32] {
        self.v.rotate_right(64);
        for i in 0..64 {
            self.v[i] = (0..32)
                .map(|k| ((16 + i) as f64 * (2 * k + 1) as f64 * PI / 64.0).cos() * s[k])
                .sum();
        }
        let mut u = [0f64; 512];
        for i in 0..8 {
            for j in 0..32 {
                u[64 * i + j] = self.v[128 * i + j];
                u[64 * i + 32 + j] = self.v[128 * i + 96 + j];
            }
        }
        std::array::from_fn(|j| {
            (0..16)
                .map(|i| u[32 * i + j] * f64::from(SYNTHESIS_WINDOW[32 * i + j]))
                .sum()
        })
    }
}

#[test]
fn filterbank_matches_the_standard_algorithm_across_calls() {
    let mut filter = SynthesisFilter::new();
    let mut reference = Reference { v: vec![0.0; 1024] };
    for (call, slots) in [(0u32, 18usize), (1, 12), (2, 36), (3, 18)] {
        let input = noise(32 * slots, 11 + call);
        let mut output = vec![0f32; 32 * slots];
        filter.synthesize(&input, slots, &mut output);
        for t in 0..slots {
            let s: [f64; 32] = std::array::from_fn(|k| f64::from(input[32 * t + k]));
            let expected = reference.step(&s);
            for j in 0..32 {
                let value = f64::from(output[32 * t + j]);
                assert!(
                    (value - expected[j]).abs() < 2e-5,
                    "appel {call}, instant {t}, sortie {j} : {value} au lieu de {}",
                    expected[j]
                );
            }
        }
    }
    filter.reset();
    let mut output = vec![1f32; 32 * 18];
    filter.synthesize(&[0.0; 576], 18, &mut output);
    assert!(
        output.iter().all(|&value| value == 0.0),
        "état oublié après reset"
    );
}

/// Mesure de vitesse : `cargo test --release microbench_synthesis -- --ignored --nocapture`.
#[test]
#[ignore]
fn microbench_synthesis() {
    let mut filter = SynthesisFilter::new();
    let mut input = noise(576, 3);
    let mut output = [0f32; 576];
    let mut best = std::time::Duration::MAX;
    for _ in 0..25 {
        let started = std::time::Instant::now();
        for _ in 0..20_000 {
            filter.synthesize(&input, 18, &mut output);
            input[0] = output[5] * 1e-3;
        }
        best = best.min(started.elapsed());
    }
    println!(
        "synthèse : {:.2} ns par échantillon",
        best.as_nanos() as f64 / (20_000.0 * 576.0)
    );
}
