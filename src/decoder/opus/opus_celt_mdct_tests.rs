use super::*;
use crate::decoder::opus::opus_celt_tables::WINDOW;

/// MDCT inverse d'un bloc isolé (sans queue précédente).
fn inverse(mdct: &mut CeltMdct, coefficients: &[f32], shift: usize) -> Vec<f32> {
    let half = 960 >> shift;
    let mut output = vec![0f32; half + WINDOW.len() / 2];
    mdct.backward(coefficients, &mut output, &WINDOW, shift, 1);
    output
}

/// Spectre nul : silence ; somme de spectres : somme des sorties.
#[test]
fn zero_spectrum_gives_silence_and_transform_is_linear() {
    let mut mdct = CeltMdct::new();
    for shift in 0..4 {
        let half = 960 >> shift;
        let zero = vec![0f32; half];
        assert!(inverse(&mut mdct, &zero, shift).iter().all(|&value| value == 0.0));
        let a: Vec<f32> = (0..half).map(|i| ((i * 37 % 101) as f32 - 50.0) / 50.0).collect();
        let b: Vec<f32> = (0..half).map(|i| ((i * 53 % 89) as f32 - 44.0) / 44.0).collect();
        let sum: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + y).collect();
        let (ya, yb, ysum) =
            (inverse(&mut mdct, &a, shift), inverse(&mut mdct, &b, shift), inverse(&mut mdct, &sum, shift));
        for i in 0..ysum.len() {
            assert!((ysum[i] - ya[i] - yb[i]).abs() < 1e-3, "décalage {shift}, échantillon {i}");
        }
    }
}
