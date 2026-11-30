use super::*;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};
use std::f64::consts::PI;
use std::io;

fn db(magnitude: f64) -> f64 {
    20.0 * magnitude.log10()
}

fn sine(frequency: f64, rate: u32, frames: usize, amplitude: f64) -> Vec<f32> {
    (0..frames).map(|index| (amplitude * (2.0 * PI * frequency * index as f64 / f64::from(rate)).sin()) as f32).collect()
}

fn rms(samples: &[f32]) -> f64 {
    (samples.iter().map(|&sample| f64::from(sample).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
}

#[test]
fn cookbook_filters_have_the_expected_shape() {
    let rate = 48_000;
    let peak = Biquad::design(EqFilter::Peak, 1_000.0, 6.0, 1.0, rate).unwrap();
    assert!((db(peak.magnitude(1_000.0, rate)) - 6.0).abs() < 1e-9);
    assert!(db(peak.magnitude(20.0, rate)).abs() < 0.01);
    assert!(db(peak.magnitude(20_000.0, rate)).abs() < 0.05);

    let low_shelf = Biquad::design(EqFilter::LowShelf, 200.0, -8.0, 0.707, rate).unwrap();
    assert!((db(low_shelf.magnitude(5.0, rate)) + 8.0).abs() < 0.01);
    assert!((db(low_shelf.magnitude(200.0, rate)) + 4.0).abs() < 1e-6, "milieu de pente à la moitié du gain");
    assert!(db(low_shelf.magnitude(15_000.0, rate)).abs() < 0.01);

    let high_shelf = Biquad::design(EqFilter::HighShelf, 4_000.0, 5.0, 0.707, rate).unwrap();
    assert!((db(high_shelf.magnitude(23_000.0, rate)) - 5.0).abs() < 0.05);
    assert!(db(high_shelf.magnitude(50.0, rate)).abs() < 0.01);

    let low_pass = Biquad::design(EqFilter::LowPass, 2_000.0, 0.0, f64::from(DEFAULT_Q), rate).unwrap();
    assert!((db(low_pass.magnitude(2_000.0, rate)) + 3.0103).abs() < 1e-3);
    assert!(db(low_pass.magnitude(20.0, rate)).abs() < 1e-3);
    let high_pass = Biquad::design(EqFilter::HighPass, 80.0, 0.0, f64::from(DEFAULT_Q), rate).unwrap();
    assert!(db(high_pass.magnitude(20.0, rate)) < -20.0);
    assert!(db(high_pass.magnitude(1_000.0, rate)).abs() < 0.01);

    let notch = Biquad::design(EqFilter::Notch, 50.0, 0.0, 10.0, rate).unwrap();
    assert!(notch.magnitude(50.0, rate) < 1e-6);
    let band_pass = Biquad::design(EqFilter::BandPass, 3_000.0, 0.0, 2.0, rate).unwrap();
    assert!(db(band_pass.magnitude(3_000.0, rate)).abs() < 1e-9);
    let all_pass = Biquad::design(EqFilter::AllPass, 900.0, 0.0, 0.707, rate).unwrap();
    for frequency in [20.0, 900.0, 15_000.0] {
        assert!((all_pass.magnitude(frequency, rate) - 1.0).abs() < 1e-9);
    }
    assert!(Biquad::design(EqFilter::Gain, 0.0, 3.0, 1.0, rate).is_none());
}

#[test]
fn measured_response_matches_the_computed_curve() {
    // Sinusoïdes filtrées : niveau mesuré une fois le régime établi, comparé à la courbe.
    // 384 kHz avec un plateau à 20 Hz : la double précision garde le filtre stable et juste.
    for rate in [44_100, 384_000] {
        let settings = EqualizerSettings {
            auto_preamp: false,
            preamp_db: -2.0,
            bands: vec![EqBand::low_shelf(20.0, 6.0, 0.7), EqBand::peak(1_000.0, -5.0, 2.0), EqBand::high_shelf(8_000.0, 3.0, 0.7), EqBand::high_pass(10.0, 0.707)],
        };
        let reference = Equalizer::new(&settings, rate, 1);
        assert!((reference.preamp_db() + 2.0).abs() < 1e-12);
        for frequency in [30.0, 250.0, 1_000.0, 3_000.0, 12_000.0] {
            let mut equalizer = Equalizer::new(&settings, rate, 1);
            let frames = rate as usize; // 1 s
            let mut samples = sine(frequency, rate, frames, 0.25);
            equalizer.process(0, &mut samples);
            let settled = &samples[frames / 2..];
            let measured = db(rms(settled) / (0.25 / 2f64.sqrt()));
            let expected = reference.response_db(frequency, 0);
            assert!((measured - expected).abs() < 0.02, "{rate} Hz, {frequency} Hz : mesuré {measured:.3} dB, attendu {expected:.3} dB");
        }
    }
}

#[test]
fn neutral_settings_leave_samples_intact() {
    assert!(EqualizerSettings::default().is_neutral());
    assert!(EqualizerSettings::preset(EqPreset::Flat).is_neutral());
    let disabled = EqualizerSettings::new(vec![EqBand { enabled: false, ..EqBand::peak(100.0, 9.0, 1.0) }]);
    assert!(disabled.is_neutral());
    let mut equalizer = Equalizer::new(&disabled, 44_100, 2);
    assert!(equalizer.is_neutral());
    let source = sine(440.0, 44_100, 1_000, 0.9);
    let mut samples = source.clone();
    equalizer.process(0, &mut samples);
    assert_eq!(samples, source);

    assert!(!EqualizerSettings::new(vec![EqBand::low_pass(10_000.0, 0.707)]).is_neutral());
    assert!(!Equalizer::new(&EqualizerSettings::preset(EqPreset::Rock), 44_100, 2).is_neutral());
}

#[test]
fn auto_preamp_keeps_the_curve_under_full_scale() {
    for preset in EqPreset::ALL {
        let settings = EqualizerSettings::preset(preset);
        let equalizer = Equalizer::new(&settings, 48_000, 2);
        let mut maximum = f64::NEG_INFINITY;
        for index in 0..4_000 {
            let frequency = 10.0 * (2_350.0f64).powf(index as f64 / 3_999.0);
            maximum = maximum.max(equalizer.response_db(frequency, 0));
        }
        assert!(maximum <= 1e-4, "{preset:?} : {maximum} dB");
        let boosts = preset.gains_db().iter().any(|&gain| gain > 0.0);
        if boosts {
            assert!(maximum > -0.01, "{preset:?} : atténuation juste suffisante ({maximum} dB)");
        } else {
            assert_eq!(equalizer.preamp_db(), 0.0, "{preset:?} : rien à compenser");
        }
    }

    // Un préampli manuel suffisant : l'automatique n'ajoute rien.
    let settings = EqualizerSettings { preamp_db: -10.0, ..EqualizerSettings::new(vec![EqBand::peak(100.0, 6.0, 1.0)]) };
    assert!((Equalizer::new(&settings, 48_000, 2).preamp_db() + 10.0).abs() < 1e-12);
    // Insuffisant : complété.
    let settings = EqualizerSettings { preamp_db: -2.0, ..EqualizerSettings::new(vec![EqBand::peak(100.0, 6.0, 1.0)]) };
    assert!((Equalizer::new(&settings, 48_000, 2).preamp_db() + 6.0).abs() < 1e-6);
    // Bande étroite : son sommet est trouvé.
    let settings = EqualizerSettings::new(vec![EqBand::peak(3_333.0, 9.0, 40.0)]);
    assert!((Equalizer::new(&settings, 48_000, 2).preamp_db() + 9.0).abs() < 1e-6);
}

#[test]
fn bands_can_target_one_channel() {
    let settings = EqualizerSettings {
        auto_preamp: false,
        bands: vec![EqBand::peak(1_000.0, 6.0, 1.0).on_channels(&[1]), EqBand::gain(-3.0).on_channels(&[0])],
        ..EqualizerSettings::default()
    };
    assert_eq!(settings.referenced_channels(), 2);
    let mut equalizer = Equalizer::new(&settings, 48_000, 2);
    assert!((equalizer.response_db(1_000.0, 1) - 6.0).abs() < 1e-9);
    assert!((equalizer.response_db(1_000.0, 0) + 3.0).abs() < 1e-9);
    let source = sine(1_000.0, 48_000, 4_800, 0.5);
    let mut planes = vec![source.clone(), source.clone()];
    equalizer.process_planes(&mut planes, 4_800);
    let half = 10f64.powf(-3.0 / 20.0);
    assert!(planes[0].iter().zip(&source).all(|(&out, &input)| (f64::from(out) - f64::from(input) * half).abs() < 1e-6));
    assert!(rms(&planes[1][2_400..]) > rms(&source[2_400..]) * 1.9);

    // Préampli automatique : même atténuation sur les deux canaux (balance gardée).
    let auto = EqualizerSettings { auto_preamp: true, ..settings };
    let equalizer = Equalizer::new(&auto, 48_000, 2);
    assert!((equalizer.preamp_db() + 6.0).abs() < 1e-6);
    assert!((equalizer.response_db(1_000.0, 0) + 9.0).abs() < 1e-6);
}

#[test]
fn reset_forgets_the_filter_memory() {
    let settings = EqualizerSettings::new(vec![EqBand::low_shelf(60.0, 8.0, 0.7)]);
    let mut equalizer = Equalizer::new(&settings, 44_100, 1);
    let mut first = sine(50.0, 44_100, 2_000, 0.5);
    let copy = first.clone();
    equalizer.process(0, &mut first);
    equalizer.reset();
    let mut second = copy;
    equalizer.process(0, &mut second);
    assert_eq!(first, second);
}

#[test]
fn presets_and_validation() {
    for preset in EqPreset::ALL {
        assert_eq!(preset.name().parse::<EqPreset>().unwrap(), preset);
    }
    assert_eq!("Bass Boost".parse::<EqPreset>().unwrap(), EqPreset::BassBoost);
    assert!("inconnu".parse::<EqPreset>().is_err());
    let graphic = EqualizerSettings::preset(EqPreset::BassBoost);
    assert_eq!(graphic.bands.len(), 10);
    assert_eq!(graphic.bands[0].frequency, 31.0);
    assert_eq!(graphic.bands[0].gain_db, 6.0);

    assert!(EqualizerSettings::preset(EqPreset::Rock).validate().is_ok());
    for band in [EqBand::peak(f32::NAN, 1.0, 1.0), EqBand::peak(100.0, 1.0, 0.0), EqBand::peak(100.0, 60.0, 1.0), EqBand::low_pass(-5.0, 0.7)] {
        let error = EqualizerSettings::new(vec![band]).validate().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    // Gain plat : ni fréquence ni Q exigés.
    assert!(EqualizerSettings::new(vec![EqBand::gain(-3.0)]).validate().is_ok());
}

/// Source entière en mémoire, rendue par blocs de 1 000 trames.
struct MemoryDecoder {
    planes: Vec<Vec<i32>>,
    position: usize,
    block: Vec<Vec<i32>>,
}

impl AudioDecoder for MemoryDecoder {
    fn spec(&self) -> AudioSpec {
        AudioSpec { sample_rate: 48_000, channels: 2, format: SampleFormat::Int { bits: 16 } }
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.planes[0].len() as u64)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let end = (self.position + 1_000).min(self.planes[0].len());
        if end == self.position {
            return Ok(None);
        }
        self.block = self.planes.iter().map(|plane| plane[self.position..end].to_vec()).collect();
        let frames = end - self.position;
        self.position = end;
        Ok(Some(AudioBlock { spec: self.spec(), frames, planes: AudioPlanes::Int(&self.block) }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        self.position = (frame as usize).min(self.planes[0].len());
        Ok(self.position as u64)
    }
}

#[test]
fn equalized_decoder_filters_blocks_and_resets_on_seek() {
    let source: Vec<i32> = (0..5_000).map(|index| ((index * 7_919) % 20_000) - 10_000).collect();
    let decoder = MemoryDecoder { planes: vec![source.clone(), source.clone()], position: 0, block: Vec::new() };
    let settings = EqualizerSettings::preset(EqPreset::Loudness);
    let mut equalized = EqualizedDecoder::new(Box::new(decoder), &settings).unwrap();
    assert_eq!(equalized.spec().format, SampleFormat::Float);
    assert_eq!(equalized.total_frames(), Some(5_000));

    let mut expected: Vec<f32> = source.iter().map(|&sample| sample as f32 / 32_768.0).collect();
    Equalizer::new(&settings, 48_000, 2).process(0, &mut expected);
    let mut output = Vec::new();
    while let Some(block) = equalized.next_block().unwrap() {
        let AudioPlanes::Float(planes) = block.planes else { panic!("flottants attendus") };
        output.extend_from_slice(&planes[0][..block.frames]);
    }
    assert_eq!(output, expected);

    // Après un déplacement au début, le filtre repart de zéro : même sortie.
    assert_eq!(equalized.seek(0).unwrap(), 0);
    let block = equalized.next_block().unwrap().unwrap();
    let AudioPlanes::Float(planes) = block.planes else { panic!() };
    assert_eq!(planes[0][..1_000], expected[..1_000]);
}

#[cfg(feature = "serde")]
#[test]
fn settings_round_trip_through_json() {
    let settings = EqualizerSettings { preamp_db: -3.5, ..EqualizerSettings::preset(EqPreset::Vocal) };
    let json = serde_json::to_string(&settings).unwrap();
    assert_eq!(serde_json::from_str::<EqualizerSettings>(&json).unwrap(), settings);
    // Champs absents : valeurs par défaut (préampli automatique, bande active, tous canaux).
    let short: EqualizerSettings = serde_json::from_str(r#"{"bands":[{"filter":"LowShelf","frequency":105,"gain_db":4}]}"#).unwrap();
    assert!(short.auto_preamp);
    assert_eq!(short.bands, vec![EqBand::low_shelf(105.0, 4.0, DEFAULT_Q)]);
}
