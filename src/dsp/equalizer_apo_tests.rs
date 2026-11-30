use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn reads_an_autoeq_parametric_file() {
    let text = "Preamp: -6.2 dB\r\n\
Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70\r\n\
Filter 2: ON PK Fc 2900 Hz Gain -3.1 dB Q 1.90\r\n\
Filter 3: ON HSC Fc 10000 Hz Gain 2.0 dB Q 0.70\r\n";
    let import = parse_equalizer_apo(text);
    assert!(import.ignored.is_empty(), "{:?}", import.ignored);
    let settings = import.settings;
    assert!(!settings.auto_preamp, "le fichier porte son préampli");
    assert!(close(settings.preamp_db, -6.2));
    assert_eq!(settings.bands, vec![EqBand::low_shelf(105.0, 5.5, 0.7), EqBand::peak(2_900.0, -3.1, 1.9), EqBand::high_shelf(10_000.0, 2.0, 0.7)]);
}

#[test]
fn reads_every_filter_form() {
    let text = "# Commentaire\n\
Filter: ON PK Fc 50 Hz Gain -3.0 dB Q 10.00\n\
Filter 2: ON PEQ Fc 100 Hz Gain 1.0 dB BW Oct 1.0 # largeur en octaves\n\
Filter 3: ON Modal Fc 100 Hz Gain 3.0 dB Q 5.41 T60 target 100 ms\n\
Filter 4: ON LP Fc 8000 Hz\n\
Filter 5: ON HPQ Fc 20.0 Hz Q 0.500\n\
Filter 6: ON BP Fc 1000 Hz Q 0.100\n\
Filter 7: ON NO Fc 800 Hz\n\
Filter 8: ON AP Fc 900 Hz Q 0.707\n\
Filter 9: ON LS Fc 300 Hz Gain 5.0 dB\n\
Filter 10: ON HSC 12 dB Fc 100 Hz Gain -6.0 dB\n\
Filter 11: OFF PK Fc 400 Hz Gain 4 dB Q 1\n\
filter 12: on pk fc 600 hz gain 2 db q 2\n";
    let import = parse_equalizer_apo(text);
    assert!(import.ignored.is_empty(), "{:?}", import.ignored);
    let bands = import.settings.bands;
    assert_eq!(bands.len(), 12);
    assert_eq!((bands[0].filter, bands[0].frequency, bands[0].gain_db, bands[0].q), (EqFilter::Peak, 50.0, -3.0, 10.0));
    // BW 1 octave → Q √2.
    assert!(close(bands[1].q, std::f32::consts::SQRT_2));
    assert_eq!((bands[2].filter, bands[2].q), (EqFilter::Peak, 5.41));
    assert_eq!((bands[3].filter, bands[3].q), (EqFilter::LowPass, DEFAULT_Q));
    assert_eq!((bands[4].filter, bands[4].q), (EqFilter::HighPass, 0.5));
    assert_eq!((bands[5].filter, bands[5].q), (EqFilter::BandPass, 0.1));
    assert_eq!((bands[6].filter, bands[6].q), (EqFilter::Notch, DEFAULT_Q));
    assert_eq!(bands[7].filter, EqFilter::AllPass);
    // Plateau sans Q : pente 0,9 ; « 12 dB » : pente 1 (Q 0,707 quel que soit le gain).
    let a = 10f64.powf(5.0 / 40.0);
    let slope_q = 1.0 / ((a + 1.0 / a) * (1.0 / 0.9 - 1.0) + 2.0).sqrt();
    assert_eq!(bands[8].filter, EqFilter::LowShelf);
    assert!(close(bands[8].q, slope_q as f32));
    assert_eq!(bands[9].filter, EqFilter::HighShelf);
    assert!(close(bands[9].q, std::f32::consts::FRAC_1_SQRT_2));
    assert!(!bands[10].enabled);
    assert_eq!((bands[11].frequency, bands[11].gain_db, bands[11].q), (600.0, 2.0, 2.0));
}

#[test]
fn channel_lines_scope_the_following_filters() {
    let text = "Preamp: -3 dB\n\
Channel: L\n\
Preamp: -1.5 dB\n\
Filter: ON PK Fc 100 Hz Gain 2 dB Q 1\n\
Channel: 2\n\
Filter: ON PK Fc 200 Hz Gain 2 dB Q 1\n\
Channel: 1 2 C\n\
Filter: ON PK Fc 300 Hz Gain 2 dB Q 1\n\
Channel: all\n\
Filter: ON PK Fc 400 Hz Gain 2 dB Q 1\n";
    let settings = parse_equalizer_apo(text).settings;
    assert!(close(settings.preamp_db, -3.0));
    let scoped: Vec<(EqFilter, f32, Vec<u8>)> = settings.bands.iter().map(|band| (band.filter, band.frequency, band.channels.clone())).collect();
    assert_eq!(
        scoped,
        vec![
            (EqFilter::Gain, 0.0, vec![0]),
            (EqFilter::Peak, 100.0, vec![0]),
            (EqFilter::Peak, 200.0, vec![1]),
            (EqFilter::Peak, 300.0, vec![0, 1, 2]),
            (EqFilter::Peak, 400.0, vec![]),
        ]
    );
    assert!(close(settings.bands[0].gain_db, -1.5));
}

#[test]
fn unsupported_lines_are_reported() {
    let text = "Preamp: -2 dB\n\
Filter 1: ON LS 6dB Fc 50.0 Hz Gain 7.2 dB\n\
Filter 2: ON IIR Order 2 Coefficients 0.03 0.07 0.03 1.27 -1.84 0.72\n\
Delay: 10 ms\n\
GraphicEQ: 25 -3; 100 2\n\
Channel: XYZ\n\
n'importe quoi\n\
Filter 3: ON PK Fc 1000 Hz Gain 1 dB\n\
Filter 4: ON PK Fc 1000 Hz Gain 1 dB Q 1\n";
    let import = parse_equalizer_apo(text);
    let lines: Vec<usize> = import.ignored.iter().map(|(line, _, _)| *line).collect();
    assert_eq!(lines, vec![2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(import.settings.bands.len(), 1);
    assert_eq!(import.ignored[0].1, "Filter 1: ON LS 6dB Fc 50.0 Hz Gain 7.2 dB");
}

#[test]
fn export_reads_back_identically() {
    let settings = EqualizerSettings {
        preamp_db: -4.5,
        auto_preamp: false,
        bands: vec![
            EqBand::low_shelf(105.0, 5.5, 0.7),
            EqBand::peak(2_900.0, -3.1, 1.9),
            EqBand::high_pass(20.0, 0.5),
            EqBand::peak(6_000.0, 2.0, 3.0).on_channels(&[1]),
            EqBand::gain(-1.0).on_channels(&[0]),
            EqBand { enabled: false, ..EqBand::notch(50.0, 10.0) },
            EqBand::all_pass(900.0, 0.707).on_channels(&[2]),
        ],
    };
    let text = to_equalizer_apo(&settings);
    assert!(text.starts_with("Preamp: -4.5 dB\n"), "{text}");
    assert!(text.contains("Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.7\n"), "{text}");
    assert!(text.contains("Channel: R\n") && text.contains("Channel: L\n") && text.contains("Channel: 3\n"), "{text}");
    let import = parse_equalizer_apo(&text);
    assert!(import.ignored.is_empty(), "{:?}", import.ignored);
    let back = import.settings;
    assert_eq!(back.preamp_db, settings.preamp_db);
    // Même ensemble de bandes (regroupées par canaux).
    assert_eq!(back.bands.len(), settings.bands.len());
    for band in &settings.bands {
        assert!(back.bands.contains(band), "{band:?} absent de {:?}", back.bands);
    }

    // Préampli automatique : le préampli écrit est celui appliqué.
    let auto = EqualizerSettings::new(vec![EqBand::peak(100.0, 6.0, 1.0)]);
    assert!(to_equalizer_apo(&auto).starts_with("Preamp: -6 dB\n"));
}
