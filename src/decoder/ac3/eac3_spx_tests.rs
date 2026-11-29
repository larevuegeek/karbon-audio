use super::*;

#[test]
fn attenuation_matches_table_e_2_12() {
    // Tableau E.2.12 : codes 0, 2, 17 et 31.
    for (code, expected) in [
        (0, [0.954841604, 0.911722489, 0.870550563]),
        (2, [0.870550563, 0.757858283, 0.659753955]),
        (17, [0.435275282, 0.189464571, 0.082469244]),
        (31, [0.227930622, 0.051952369, 0.011841536]),
    ] {
        for (index, value) in expected.into_iter().enumerate() {
            assert!((attenuation(code, index) - value).abs() < 1e-6, "code {code}, rang {index}");
        }
    }
}

#[test]
fn blending_preserves_energy_and_copies_low_bands() {
    let (noise, signal) = blend_factors(133, 12, 157, 0.25);
    assert!((noise * noise / 3.0 + signal * signal - 1.0).abs() < 1e-6);
    let bands = SpxBands {
        copy_start: 25,
        begin: 61,
        end: 85,
        count: 2,
        sizes: [12; 17],
    };
    let channel = SpxChannel {
        noise: [0.0; 17],
        signal: [1.0; 17],
        attenuation: None,
    };
    let mut coefficients = [0.0f32; 256];
    for (index, value) in coefficients[25..61].iter_mut().enumerate() {
        *value = index as f32;
    }
    apply_spectral_extension(&bands, &channel, &mut Ac3Random::new(), &mut coefficients);
    assert_eq!(coefficients[61..85], coefficients[25..49]);
}
