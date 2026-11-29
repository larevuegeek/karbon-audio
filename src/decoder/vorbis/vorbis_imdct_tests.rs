use super::*;

/// Définition directe, en double précision.
fn reference(spectrum: &[f32]) -> Vec<f64> {
    let half = spectrum.len();
    let size = 2 * half;
    (0..size)
        .map(|n| {
            spectrum
                .iter()
                .enumerate()
                .map(|(k, &value)| {
                    let angle = PI / (2.0 * size as f64) * ((2 * n + 1 + half) * (2 * k + 1)) as f64;
                    f64::from(value) * angle.cos()
                })
                .sum()
        })
        .collect()
}

#[test]
fn matches_the_direct_definition_for_every_vorbis_block_size() {
    for exponent in 6..=11 {
        let size = 1usize << exponent;
        let spectrum: Vec<f32> = (0..size / 2)
            .map(|k| ((k * 7919 % 113) as f32 - 56.0) / 17.0)
            .collect();
        let mut imdct = VorbisImdct::new(size);
        let mut output = vec![0.0; size];
        imdct.transform_full(&spectrum, &mut output);
        let expected = reference(&spectrum);
        let scale = expected.iter().fold(0.0f64, |max, value| max.max(value.abs()));
        for (index, (&actual, &expected)) in output.iter().zip(&expected).enumerate() {
            assert!(
                (f64::from(actual) - expected).abs() <= scale * 2e-6,
                "taille {size}, indice {index} : {actual} au lieu de {expected}"
            );
        }
    }
}

#[test]
fn largest_block_is_consistent_with_its_symmetries() {
    let size = 8192;
    let spectrum: Vec<f32> = (0..size / 2).map(|k| ((k % 37) as f32 - 18.0) * 0.01).collect();
    let mut imdct = VorbisImdct::new(size);
    let mut output = vec![0.0; size];
    imdct.transform_full(&spectrum, &mut output);
    let half = size / 2;
    for n in 0..half {
        assert_eq!(output[n], -output[half - 1 - n]);
        assert_eq!(output[half + n], output[size - 1 - n]);
    }
}

#[cfg(feature = "compare-symphonia")]
#[test]
#[ignore = "mesure de vitesse manuelle"]
fn imdct_speed() {
    for size in [256, 2048] {
        let spectrum: Vec<f32> = (0..size / 2).map(|k| ((k % 37) as f32 - 18.0) * 0.01).collect();
        let mut imdct = VorbisImdct::new(size);
        let mut output = vec![0.0; size];
        let mut best = std::time::Duration::MAX;
        for _ in 0..20 {
            let started = std::time::Instant::now();
            for _ in 0..4000 {
                imdct.transform_full(&spectrum, &mut output);
            }
            best = best.min(started.elapsed());
        }
        let mut theirs = symphonia::core::dsp::mdct::Imdct::new(size / 2);
        let mut best_theirs = std::time::Duration::MAX;
        for _ in 0..20 {
            let started = std::time::Instant::now();
            for _ in 0..4000 {
                theirs.imdct(&spectrum, &mut output);
            }
            best_theirs = best_theirs.min(started.elapsed());
        }
        println!(
            "IMDCT {size} ×4000 : {best:?}, Symphonia {best_theirs:?} ({})",
            output[5]
        );
    }
}
