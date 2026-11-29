use super::*;

/// Transformée de la norme, calcul direct (§ 7.2.3.2 inversé) :
/// Σ X[k] cos(π(2k + 1)(2n + 1)/(2N) + π(2k + 1)(1 + alpha)/4), n < N.
fn direct(coefficients: &[f32], length: usize, alpha: i32) -> Vec<f64> {
    (0..length)
        .map(|n| {
            coefficients
                .iter()
                .enumerate()
                .map(|(k, &x)| {
                    let phase = PI / (2.0 * length as f64) * ((2 * n + 1) * (2 * k + 1)) as f64
                        + PI / 4.0 * (2 * k + 1) as f64 * f64::from(1 + alpha);
                    f64::from(x) * phase.cos()
                })
                .sum()
        })
        .collect()
}

fn spectrum(seed: u32) -> [f32; 256] {
    let mut state = seed;
    std::array::from_fn(|_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as f32 / 16_777_216.0 - 0.5
    })
}

/// Sortie attendue : pcm = 2·(w·x + retard), x = -IMDCT, deux blocs enchaînés.
fn expected(first: &[f32; 256], second: &[f32; 256], short: bool, window: &[f32; 256]) -> Vec<f64> {
    let w = |n: usize| f64::from(if n < 256 { window[n] } else { window[511 - n] });
    let long = |x: &[f32; 256]| direct(x, 512, 0);
    let previous = long(first);
    let current = if short {
        let even: Vec<f32> = (0..128).map(|k| second[2 * k]).collect();
        let odd: Vec<f32> = (0..128).map(|k| second[2 * k + 1]).collect();
        let mut both = direct(&even, 256, -1);
        both.extend(direct(&odd, 256, 1));
        both
    } else {
        long(second)
    };
    (0..256)
        .map(|n| 2.0 * (-w(n) * current[n] - w(256 + n) * previous[256 + n]))
        .collect()
}

#[test]
fn long_and_short_blocks_match_the_standard_equations() {
    for short in [false, true] {
        let mut imdct = Ac3Imdct::new();
        let (first, second) = (spectrum(1), spectrum(2));
        let mut delay = [0.0; 256];
        let mut output = [0.0f32; 256];
        imdct.transform(&first, false, &mut delay, &mut output);
        imdct.transform(&second, short, &mut delay, &mut output);
        let reference = expected(&first, &second, short, &imdct.window);
        let error: f64 = output.iter().zip(&reference).map(|(&a, b)| (f64::from(a) - b).powi(2)).sum();
        let energy: f64 = reference.iter().map(|b| b * b).sum();
        assert!(10.0 * (energy / error).log10() > 110.0, "short = {short}");
    }
}
