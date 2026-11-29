use super::super::dts_lbr_test_streams::{LbrSpec, TestTone, lbr_component};
use super::*;

/// En-tête d'initialisation seul (suivi d'un chunk de trame vide).
fn init_header(sample_rate_code: u8, mask: u16, flags: u8, version: u16) -> Vec<u8> {
    let mut bytes = vec![0x0A, 0x80, 0x19, 0x21, 2, sample_rate_code];
    bytes.extend(mask.to_le_bytes());
    bytes.extend(version.to_le_bytes());
    bytes.extend([flags, 0x00]);
    bytes.extend(64_000u16.to_le_bytes());
    bytes.extend(64_000u16.to_le_bytes());
    bytes.extend([0x06, 0x00]);
    bytes
}

fn parse(decoder: &mut LbrDecoder, bytes: &[u8]) -> io::Result<()> {
    decoder.parse(bytes, bytes.len())
}

#[test]
fn derives_the_layout_from_the_initialization_header() {
    // (code, masque, indicateurs) → fréquence, FreqRange, sous-bandes, mono de/à, canaux.
    let cases = [
        (12, 0x0002, 0x08, 48_000, 2, 16, 2, 16, 2),
        (12, 0x000F, 0x16, 48_000, 2, 32, 2, 18, 5),
        (6, 0x0006, 0x14, 44_100, 2, 32, 2, 20, 4),
        (11, 0x0003, 0x14, 24_000, 1, 16, 2, 16, 3),
        (0, 0x0001, 0x14, 8_000, 0, 8, 4, 8, 1),
        (12, 0x0001, 0x10, 48_000, 2, 8, 2, 8, 1),
    ];
    for (code, mask, flags, rate, range, subbands, min_mono, max_mono, channels) in cases {
        let mut decoder = LbrDecoder::new();
        parse(&mut decoder, &init_header(code, mask, flags, 0x0800)).unwrap();
        assert_eq!(decoder.sample_rate, rate, "{code}");
        assert_eq!(decoder.freq_range, range, "{code}");
        assert_eq!(decoder.nsubbands, subbands, "{code}");
        assert_eq!(decoder.min_mono_subband, min_mono, "{code}");
        assert_eq!(decoder.max_mono_subband, max_mono, "{code}");
        assert_eq!(decoder.output_channels(), channels, "{code}");
        assert_eq!(decoder.frame_samples(), 1024 << range);
    }
}

#[test]
fn orders_pairs_before_the_centre_and_keeps_the_lfe_only_at_48_khz() {
    let mut decoder = LbrDecoder::new();
    parse(&mut decoder, &init_header(12, 0x000F, 0x16, 0x0800)).unwrap();
    let (speakers, count) = decoder.speakers();
    assert_eq!(
        speakers[..count],
        [
            SPEAKER_L,
            SPEAKER_R,
            SPEAKER_LS,
            SPEAKER_RS,
            SPEAKER_C,
            SPEAKER_LFE1
        ]
    );
    let mut decoder = LbrDecoder::new();
    parse(&mut decoder, &init_header(6, 0x000F, 0x16, 0x0800)).unwrap();
    assert!(!decoder.has_lfe());
    // Downmix stéréo incorporé : seule la paire du downmix est décodée.
    let mut decoder = LbrDecoder::new();
    parse(&mut decoder, &init_header(12, 0x000F, 0x36, 0x0800)).unwrap();
    assert_eq!(decoder.nchannels, 2);
    assert_eq!(decoder.nchannels_total, 7);
    assert_eq!(decoder.speakers().1, 2);
}

#[test]
fn rejects_unsupported_or_uninitialized_headers() {
    for (code, mask, flags, version) in [
        (13, 0x0002, 0x14, 0x0800), // 96 kHz
        (16, 0x0002, 0x14, 0x0800), // fréquence inconnue
        (12, 0x0010, 0x14, 0x0800), // aucun canal principal
        (12, 0x0002, 0x14, 0x0900), // autre version majeure
        (12, 0x0002, 0x54, 0x0800), // downmix multicanal
        (12, 0x0002, 0x04, 0x0800), // limitation aux 2/3
        (0, 0x0002, 0x08, 0x0800),  // limitation au-delà de la bande
    ] {
        let mut decoder = LbrDecoder::new();
        assert!(parse(&mut decoder, &init_header(code, mask, flags, version)).is_err());
        assert_eq!(decoder.sample_rate, 0);
    }
    let mut decoder = LbrDecoder::new();
    let sync_only = [0x0A, 0x80, 0x19, 0x21, 1, 0x06, 0x00];
    assert!(parse(&mut decoder, &sync_only).is_err());
    parse(&mut decoder, &init_header(12, 0x0002, 0x08, 0x0800)).unwrap();
    parse(&mut decoder, &sync_only).unwrap();
    assert!(parse(&mut decoder, &[0x0A, 0x80, 0x19, 0x21, 3]).is_err());
    assert!(parse(&mut decoder, &[0x0A, 0x80, 0x19, 0x22, 1]).is_err());
}

#[test]
fn noise_follows_the_reference_congruential_generator() {
    let mut decoder = LbrDecoder::new();
    decoder.sb_scf[5] = 1.0;
    let expected = [1_103_527_590u32, 2_524_885_223, 662_824_084];
    for value in expected {
        assert_eq!(decoder.lbr_rand(5), value as i32 as f32);
    }
}

/// Énergie de `samples` à la fréquence `frequency` (corrélation complexe).
fn power(samples: &[f32], frequency: f64, rate: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (n, &value) in samples.iter().enumerate() {
        let angle = 2.0 * std::f64::consts::PI * frequency * n as f64 / rate;
        re += f64::from(value) * angle.cos();
        im += f64::from(value) * angle.sin();
    }
    (re * re + im * im) / samples.len() as f64
}

#[test]
fn synthesizes_a_coded_tone_at_its_spectral_line() {
    // Raie 11 + 8/32 : 11,25 × 187,5 Hz à 48 kHz (128 raies de 0 à 24 kHz).
    let spec = LbrSpec {
        tones: vec![TestTone {
            freq: 32 * 11 + 8,
            amp: 30,
            phase: 3,
        }],
        ..LbrSpec::stereo()
    };
    let component = lbr_component(&spec, true);
    let mut decoder = LbrDecoder::new();
    let mut planes = vec![vec![0.0f32; 4096]; 2];
    let mut output = Vec::new();
    for _ in 0..4 {
        parse(&mut decoder, &component).unwrap();
        decoder.filter(&mut planes);
        output.extend_from_slice(&planes[0]);
    }
    // Composante établie après la première trame (décalage tonal de 22 sous-trames).
    let steady = &output[4096..];
    let expected = 11.25 * 187.5;
    let peak = power(steady, expected, 48_000.0);
    assert!(peak > 1e-3, "{peak}");
    for other in [expected - 400.0, expected + 400.0, 1000.0, 5000.0] {
        assert!(power(steady, other, 48_000.0) < peak * 1e-3, "{other}");
    }
    assert_eq!(planes[0], planes[1]);
}

#[test]
fn flush_keeps_the_initialization_and_restart_forgets_it() {
    let component = lbr_component(&LbrSpec::stereo(), true);
    let mut decoder = LbrDecoder::new();
    parse(&mut decoder, &component).unwrap();
    let mut planes = vec![vec![0.0f32; 4096]; 2];
    decoder.filter(&mut planes);
    decoder.flush();
    assert_eq!(decoder.sample_rate, 48_000);
    assert!(
        decoder
            .history
            .iter()
            .all(|history| history.iter().all(|&value| value == 0.0))
    );
    decoder.restart();
    assert_eq!(decoder.sample_rate, 0);
    assert_eq!(decoder.rand, 1);
}

#[test]
fn survives_truncated_and_random_chunks() {
    let component = lbr_component(
        &LbrSpec {
            mask: 0x000F,
            flags: 0x16,
            lfe: Some(1000),
            ..LbrSpec::stereo()
        },
        true,
    );
    let mut seed = 0x1234_5678u32;
    let mut planes = vec![vec![0.0f32; 4096]; 6];
    for round in 0..400 {
        let mut bytes = component.clone();
        for _ in 0..1 + round % 12 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = 16 + seed as usize % (bytes.len() - 16);
            bytes[at] ^= (seed >> 24) as u8 | 1;
        }
        if round % 4 == 0 {
            bytes.truncate(4 + seed as usize % bytes.len());
        }
        // Chunks enfants aléatoires de toutes sortes.
        if round % 3 == 0 {
            bytes.truncate(component.len().min(30));
            for k in 0..200 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                bytes.push(if k % 40 == 0 {
                    [0x0A, 0x16, 0x30, 0x40, 0x50, 0x60][k / 40 % 6]
                } else {
                    (seed >> 24) as u8
                });
            }
        }
        let mut decoder = LbrDecoder::new();
        for _ in 0..3 {
            if decoder.parse(&bytes, bytes.len()).is_ok() {
                decoder.filter(&mut planes);
                assert!(
                    planes
                        .iter()
                        .all(|plane| plane.iter().all(|value| value.is_finite()))
                );
            }
        }
    }
}
