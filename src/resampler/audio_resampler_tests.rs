use super::*;

fn sine(rate: u32, frequency: f64, frames: usize, amplitude: f64) -> Vec<f32> {
    (0..frames)
        .map(|index| (amplitude * (2.0 * std::f64::consts::PI * frequency * index as f64 / f64::from(rate)).sin()) as f32)
        .collect()
}

/// Rééchantillonne en morceaux de taille variable puis termine le flux.
fn run(input: &[f32], from: u32, to: u32, chunk: usize) -> Vec<f32> {
    let mut resampler = AudioResampler::new(from, to, 1);
    let mut output = vec![Vec::new()];
    for piece in input.chunks(chunk) {
        resampler.process(&[piece], &mut output);
    }
    resampler.flush(&mut output);
    output.pop().unwrap()
}

/// Rapport signal / erreur (dB) face au sinus idéal, hors bords (régime établi).
fn snr_against_ideal(output: &[f32], rate: u32, frequency: f64, amplitude: f64) -> f64 {
    let ideal = sine(rate, frequency, output.len(), amplitude);
    let margin = output.len() / 10;
    let (mut signal, mut error) = (0.0, 0.0);
    for index in margin..output.len() - margin {
        signal += f64::from(ideal[index]).powi(2);
        error += (f64::from(output[index]) - f64::from(ideal[index])).powi(2);
    }
    10.0 * (signal / error).log10()
}

#[test]
fn keeps_in_band_tones_exact_and_aligned() {
    for (from, to, tone) in [
        (44_100, 48_000, 1_000.0),
        (48_000, 44_100, 15_000.0),
        (96_000, 44_100, 10_000.0),
        (44_100, 96_000, 18_000.0),
        (192_000, 48_000, 19_000.0),
        (352_800, 88_200, 20_000.0),
        (44_100, 44_101, 3_000.0),
    ] {
        let input = sine(from, tone, from as usize / 2, 0.5);
        let output = run(&input, from, to, 1_234);
        let expected_len = (input.len() as u64 * u64::from(to)).div_ceil(u64::from(from)) as usize;
        assert!(output.len().abs_diff(expected_len) <= 1, "{from}→{to} : {} au lieu de {expected_len}", output.len());
        let snr = snr_against_ideal(&output, to, tone, 0.5);
        assert!(snr > 85.0, "{from}→{to} à {tone} Hz : SNR {snr:.1} dB");
    }
}

#[test]
fn rejects_frequencies_above_the_new_nyquist() {
    // 30 kHz n'existe pas à 44,1 kHz : il doit disparaître au lieu de se replier à 14,1 kHz.
    let input = sine(96_000, 30_000.0, 48_000, 0.9);
    let output = run(&input, 96_000, 44_100, 4_096);
    let margin = output.len() / 10;
    let peak = output[margin..output.len() - margin]
        .iter()
        .fold(0f32, |max, &value| max.max(value.abs()));
    let attenuation = 20.0 * (f64::from(peak) / 0.9).log10();
    assert!(attenuation < -80.0, "atténuation {attenuation:.1} dB");
}

#[test]
fn output_does_not_depend_on_input_chunking() {
    let input = sine(44_100, 997.0, 20_000, 0.7);
    let whole = run(&input, 44_100, 48_000, input.len());
    let pieces = run(&input, 44_100, 48_000, 17);
    assert_eq!(whole, pieces);
}

fn run_with(input: &[f32], from: u32, to: u32, quality: ResamplerQuality) -> Vec<f32> {
    let mut resampler = AudioResampler::with_quality(from, to, 1, quality);
    let mut output = vec![Vec::new()];
    for piece in input.chunks(4_096) {
        resampler.process(&[piece], &mut output);
    }
    resampler.flush(&mut output);
    output.pop().unwrap()
}

#[test]
fn higher_qualities_reach_their_targets() {
    for (quality, in_band, rejected) in [(ResamplerQuality::Fast, 95.0, -100.0), (ResamplerQuality::High, 130.0, -130.0), (ResamplerQuality::VeryHigh, 145.0, -148.0)] {
        for (from, to, tone) in [(44_100, 48_000, 1_000.0), (96_000, 44_100, 15_000.0), (44_100, 96_000, 17_000.0)] {
            let input = sine(from, tone, from as usize / 2, 0.5);
            let snr = snr_against_ideal(&run_with(&input, from, to, quality), to, tone, 0.5);
            eprintln!("{quality:?} {from}→{to} {tone} Hz : {snr:.1} dB");
            assert!(snr > in_band, "{quality:?} {from}→{to} à {tone} Hz : SNR {snr:.1} dB");
        }
        // Repliement : 30 kHz à 96 kHz → 44,1 kHz doit disparaître.
        let output = run_with(&sine(96_000, 30_000.0, 48_000, 0.9), 96_000, 44_100, quality);
        let margin = output.len() / 10;
        let peak = output[margin..output.len() - margin].iter().fold(0f32, |max, &value| max.max(value.abs()));
        let attenuation = 20.0 * (f64::from(peak) / 0.9).log10();
        eprintln!("{quality:?} repliement : {attenuation:.1} dB");
        assert!(attenuation < rejected, "{quality:?} : atténuation {attenuation:.1} dB");
    }
}
