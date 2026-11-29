use super::*;

#[test]
fn bitexact_cosine_follows_the_reference_values() {
    // Angles utiles : multiples de 16384/256 au moins (cos(π/4) ≈ 0,7071 en Q15).
    assert_eq!(bitexact_cos(64), 32767);
    assert!(bitexact_cos(16384 - 64) < 1000);
    assert!((bitexact_cos(8192) - 23170).abs() < 8);
    // Décroissante sur [64, 16320].
    let mut previous = i32::MAX;
    for x in (64..16384).step_by(64) {
        let value = bitexact_cos(x);
        assert!(value <= previous);
        previous = value;
    }
    // log2(tan) : antisymétrique, nul pour un angle de π/4.
    assert_eq!(bitexact_log2tan(23170, 23170), 0);
    assert_eq!(bitexact_log2tan(1000, 30000), -bitexact_log2tan(30000, 1000));
}

#[test]
fn theta_resolution_is_even_and_bounded() {
    for n in [2, 4, 16, 176] {
        for b in (0..2000).step_by(17) {
            let qn = compute_qn(n, b, 10, 40, n == 2);
            assert!(qn == 1 || (qn % 2 == 0 && qn <= 256));
        }
    }
}

#[test]
fn haar_and_hadamard_reorderings_are_invertible() {
    let original: Vec<f32> = (0..64).map(|i| (i as f32 * 0.61).cos()).collect();
    let mut x = original.clone();
    haar1(&mut x, 64, 1);
    haar1(&mut x, 64, 1);
    for (a, b) in x.iter().zip(&original) {
        assert!((a - b).abs() < 1e-5);
    }
    for (stride, hadamard) in [(2, true), (4, false), (8, true), (16, true)] {
        let mut x = original.clone();
        deinterleave_hadamard(&mut x, 64 / stride, stride, hadamard);
        interleave_hadamard(&mut x, 64 / stride, stride, hadamard);
        assert_eq!(x, original);
    }
}

#[test]
fn stereo_merge_normalises_both_channels() {
    let mut x: Vec<f32> = (0..8).map(|i| (i as f32).sin()).collect();
    let mut y: Vec<f32> = (0..8).map(|i| (i as f32 * 1.3).cos() * 0.3).collect();
    renormalise(&mut x, 1.0);
    stereo_merge(&mut x, &mut y, 0.8);
    for channel in [&x, &y] {
        let norm: f32 = channel.iter().map(|value| value * value).sum();
        assert!((norm - 1.0).abs() < 1e-4);
    }
}

#[test]
fn denormalisation_applies_band_energies_and_clears_the_rest() {
    let x = vec![1.0f32; 960];
    let mut freq = vec![9.0f32; 960];
    let energies = [0f32; BANDS];
    denormalise_bands(&x, &mut freq, &energies, 17, 19, 8, false);
    assert!(freq[..8 * 40].iter().all(|&value| value == 0.0));
    assert!(freq[8 * 60..].iter().all(|&value| value == 0.0));
    // Énergie log2 nulle : amplitude 2^eMeans.
    assert!((freq[8 * 40] - celt_exp2(E_MEANS[17])).abs() < 1e-3);
    denormalise_bands(&x, &mut freq, &energies, 0, 21, 8, true);
    assert!(freq.iter().all(|&value| value == 0.0));
}
