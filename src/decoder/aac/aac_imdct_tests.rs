use super::*;

/// IMDCT de la norme, calcul direct : x[n] = scale · Σ X[k] cos(2π/N (n + n0)(k + 1/2)).
fn reference(spectrum: &[f32], scale: f64) -> Vec<f64> {
    let m = spectrum.len();
    let n = 2 * m;
    let n0 = (m as f64 + 1.0) / 2.0;
    (0..n)
        .map(|index| {
            spectrum
                .iter()
                .enumerate()
                .map(|(k, &value)| {
                    f64::from(value)
                        * (2.0 * PI / n as f64 * (index as f64 + n0) * (k as f64 + 0.5)).cos()
                })
                .sum::<f64>()
                * scale
        })
        .collect()
}

fn unfold(u: &[f32]) -> Vec<f64> {
    let m = u.len();
    let h = m / 2;
    (0..2 * m)
        .map(|n| {
            f64::from(if n < h {
                u[h + n]
            } else if n < 3 * h {
                -u[3 * h - 1 - n]
            } else {
                -u[n - 3 * h]
            })
        })
        .collect()
}

#[test]
fn fast_transform_matches_direct_formula() {
    for m in [1024, 128, 960, 120] {
        let imdct = Imdct::new(m, 2.0 / (2 * m) as f64);
        let spectrum: Vec<f32> = (0..m)
            .map(|k| ((k * 7919 % 1000) as f32 / 500.0 - 1.0) / (1.0 + k as f32 / 64.0))
            .collect();
        let mut u = vec![0.0; m];
        let mut buffers = DctBuffers::new(m);
        imdct.dct4(&spectrum, &mut u, &mut buffers);
        let expected = reference(&spectrum, 2.0 / (2 * m) as f64);
        let actual = unfold(&u);
        let peak = expected.iter().fold(0.0f64, |peak, value| peak.max(value.abs()));
        for (index, (a, e)) in actual.iter().zip(&expected).enumerate() {
            assert!((a - e).abs() <= peak * 1e-5, "M = {m}, n = {index} : {a} au lieu de {e}");
        }
    }
}
