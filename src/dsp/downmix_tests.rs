use super::downmix::{downmix_stereo, stereo_coefficients};

#[test]
fn surround_51_follows_bs775_and_never_clips() {
    let coefficients = stereo_coefficients(6);
    // L R C LFE Ls Rs : LFE écarté, centre et arrières à −3 dB, puis normalisé
    assert_eq!(coefficients[3], (0.0, 0.0));
    let (left_l, _) = coefficients[0];
    let (left_c, right_c) = coefficients[2];
    assert!((left_c / left_l - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    assert_eq!(left_c, right_c);
    let left_sum: f32 = coefficients.iter().map(|(l, _)| l).sum();
    assert!((left_sum - 1.0).abs() < 1e-6);

    // Plein niveau partout : la sortie reste à 1
    let planes = vec![vec![1.0f32; 4]; 6];
    let mut out = [Vec::new(), Vec::new()];
    downmix_stereo(&planes, 4, &coefficients, &mut out);
    assert!(out[0].iter().chain(&out[1]).all(|s| (*s - 1.0).abs() < 1e-5));
}

#[test]
fn a_centre_only_signal_lands_equally_on_both_sides() {
    let coefficients = stereo_coefficients(5);
    let mut planes = vec![vec![0.0f32; 2]; 5];
    planes[2] = vec![0.5, -0.5];
    let mut out = [Vec::new(), Vec::new()];
    downmix_stereo(&planes, 2, &coefficients, &mut out);
    assert_eq!(out[0], out[1]);
    assert!(out[0][0] > 0.0 && out[0][1] < 0.0);
}
