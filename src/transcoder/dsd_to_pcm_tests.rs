use super::*;
use crate::resampler::AudioResampler;

/// Modulateur sigma-delta d'ordre 2 : produit un vrai flux DSD à partir d'un sinus.
fn modulate(rate: u32, frequency: f64, amplitude: f64, bits: usize) -> Vec<u8> {
    let (mut first, mut second) = (0.0f64, 0.0f64);
    let mut output = vec![0u8; bits / 8];
    for index in 0..bits {
        let input = amplitude * (2.0 * std::f64::consts::PI * frequency * index as f64 / f64::from(rate)).sin();
        let feedback = if second >= 0.0 { 1.0 } else { -1.0 };
        first += input - feedback;
        second += first - feedback;
        if feedback > 0.0 {
            output[index / 8] |= 0x80 >> (index % 8);
        }
    }
    output
}

#[test]
fn recovers_a_sine_from_a_real_dsd_stream() {
    for dsd_rate in [2_822_400u32, 5_644_800] {
        let seconds_bits = dsd_rate as usize / 4; // 0,25 s
        let dsd = modulate(dsd_rate, 1_000.0, 0.5, seconds_bits);
        let mut converter = DsdToPcm::new(dsd_rate, 1).unwrap();
        assert_eq!(converter.output_rate(), 352_800);
        let mut intermediate = vec![Vec::new()];
        converter.process(&[&dsd], &mut intermediate);
        // Sortie 44,1 kHz : mesure dans la bande audio (le bruit du modulateur monte au-delà).
        let mut resampler = AudioResampler::new(352_800, 44_100, 1);
        let mut pcm = vec![Vec::new()];
        resampler.process(&[&intermediate[0]], &mut pcm);
        let pcm = &pcm[0];

        // Ajustement aux moindres carrés d'un sinus à 1 kHz (amplitude et phase libres) :
        // le reste est le bruit et la distorsion (SINAD), indépendamment du retard du filtre.
        let margin = pcm.len() / 5;
        let section = &pcm[margin..pcm.len() - margin];
        let omega = 2.0 * std::f64::consts::PI * 1_000.0 / 44_100.0;
        let (mut ss, mut sc, mut cc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (index, &value) in section.iter().enumerate() {
            let (s, c) = (omega * index as f64).sin_cos();
            ss += s * s;
            sc += s * c;
            cc += c * c;
            ys += f64::from(value) * s;
            yc += f64::from(value) * c;
        }
        let determinant = ss * cc - sc * sc;
        let a = (ys * cc - yc * sc) / determinant;
        let b = (yc * ss - ys * sc) / determinant;
        let amplitude = (a * a + b * b).sqrt();
        assert!((amplitude - 0.5).abs() < 0.01, "gain : amplitude {amplitude:.4}");
        let (mut signal, mut error) = (0.0, 0.0);
        for (index, &value) in section.iter().enumerate() {
            let (s, c) = (omega * index as f64).sin_cos();
            let fitted = a * s + b * c;
            signal += fitted * fitted;
            error += (f64::from(value) - fitted).powi(2);
        }
        let best = 10.0 * (error / signal).log10();
        // Modulateur d ordre 2 : bruit résiduel attendu sous -60 dB dans la bande audio.
        assert!(best < -60.0, "DSD {dsd_rate} : rapport erreur/signal {best:.1} dB");
    }
}

#[test]
fn silence_pattern_gives_silence_and_unsupported_rates_are_refused() {
    let mut converter = DsdToPcm::new(2_822_400, 2).unwrap();
    let silence = vec![0x69u8; 10_000];
    let mut output = vec![Vec::new(), Vec::new()];
    converter.process(&[&silence, &silence], &mut output);
    assert!(output[0].iter().all(|value| value.abs() < 1e-3));
    assert_eq!(output[0].len(), output[1].len());
    assert!(DsdToPcm::new(1_000_000, 2).is_err());
}
