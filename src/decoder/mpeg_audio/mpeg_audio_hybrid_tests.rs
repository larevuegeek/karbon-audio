use super::super::mpeg_audio_layer3_tables::TABLES;
use super::*;
use std::f64::consts::PI;

fn noise(count: usize, seed: u32) -> Vec<f32> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1u32 << 23) as f32 - 1.0
        })
        .collect()
}

/// IMDCT de la norme : x[i] = Σ X[k] cos(π/2n (2i + 1 + n/2)(2k + 1)), i = 0..n.
fn imdct_definition(input: &[f32], n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            input
                .iter()
                .enumerate()
                .map(|(k, &x)| {
                    f64::from(x)
                        * (PI / (2 * n) as f64 * (2 * i + 1 + n / 2) as f64 * (2 * k + 1) as f64)
                            .cos()
                })
                .sum()
        })
        .collect()
}

fn info(block_type: BlockType) -> GranuleChannel {
    GranuleChannel {
        block_type,
        ..GranuleChannel::default()
    }
}

#[test]
fn fast_dct_iv_matches_the_definition_on_every_lane() {
    let tables = &*TABLES;
    let values = noise(72, 1);
    let input: [Lanes; 18] =
        std::array::from_fn(|k| std::array::from_fn(|lane| values[18 * lane + k]));
    let output = dct_iv_18(&input, tables);
    for lane in 0..4 {
        for n in 0..18 {
            let expected: f64 = (0..18)
                .map(|k| {
                    f64::from(values[18 * lane + k])
                        * (PI / 18.0 * (n as f64 + 0.5) * (k as f64 + 0.5)).cos()
                })
                .sum();
            let value = f64::from(output[n][lane]);
            assert!(
                (value - expected).abs() < 2e-5,
                "voie {lane}, X[{n}] = {value}, attendu {expected}"
            );
        }
    }
}

#[test]
fn long_blocks_window_and_overlap_like_the_standard() {
    let tables = &*TABLES;
    for (block_type, window) in [
        (BlockType::Long, 0),
        (BlockType::Start, 1),
        (BlockType::End, 2),
    ] {
        let input = noise(18, 5);
        let previous = noise(18, 6);
        let mut lines = [[0f32; 32]; 18];
        let mut overlap = [[0f32; 32]; 18];
        for k in 0..18 {
            lines[k][0] = input[k];
            overlap[k][0] = previous[k];
        }
        let mut output = [0f32; 576];
        imdct(
            &info(block_type),
            &lines,
            1,
            &mut overlap,
            &mut output,
            tables,
        );
        let full = imdct_definition(&input, 36);
        for i in 0..18 {
            let expected =
                f64::from(previous[i]) + full[i] * f64::from(tables.window_long[window][i]);
            assert!(
                (f64::from(output[32 * i]) - expected).abs() < 2e-5,
                "{block_type:?} sortie {i}"
            );
            let kept = full[18 + i] * f64::from(tables.window_long[window][18 + i]);
            assert!(
                (f64::from(overlap[i][0]) - kept).abs() < 2e-5,
                "{block_type:?} recouvrement {i}"
            );
        }
    }
}

#[test]
fn short_blocks_overlap_three_windows_like_the_standard() {
    let tables = &*TABLES;
    let input = noise(18, 9);
    let mut lines = [[0f32; 32]; 18];
    for k in 0..18 {
        lines[k][5] = input[k];
    }
    let mut overlap = [[0f32; 32]; 18];
    let mut output = [0f32; 576];
    imdct(
        &info(BlockType::Short),
        &lines,
        6,
        &mut overlap,
        &mut output,
        tables,
    );
    let mut expected = [0f64; 36];
    for w in 0..3 {
        let window: Vec<f32> = (0..6).map(|k| input[3 * k + w]).collect();
        for (i, value) in imdct_definition(&window, 12).iter().enumerate() {
            expected[6 + 6 * w + i] += value * f64::from(tables.window_short[i]);
        }
    }
    for i in 0..18 {
        assert!(
            (f64::from(output[32 * i + 5]) - expected[i]).abs() < 2e-5,
            "sortie {i}"
        );
        assert!(
            (f64::from(overlap[i][5]) - expected[18 + i]).abs() < 2e-5,
            "recouvrement {i}"
        );
    }
}

#[test]
fn mixed_blocks_use_the_normal_window_below_subband_two() {
    let tables = &*TABLES;
    let values = noise(18 * 4, 4);
    let run = |block: GranuleChannel| {
        let mut lines = [[0f32; 32]; 18];
        for sb in 0..4 {
            for k in 0..18 {
                lines[k][sb] = values[18 * sb + k];
            }
        }
        let previous = noise(18 * 4, 8);
        let mut overlap = [[0f32; 32]; 18];
        for sb in 0..4 {
            for i in 0..18 {
                overlap[i][sb] = previous[18 * sb + i];
            }
        }
        let mut output = [0f32; 576];
        imdct(&block, &lines, 4, &mut overlap, &mut output, tables);
        (output, overlap)
    };
    let (_, plain) = run(info(BlockType::Start));
    let (_, mixed) = run(GranuleChannel {
        switch_point: true,
        ..info(BlockType::Start)
    });
    // Fenêtre de début : nulle sur ses 6 derniers points ; fenêtre normale : non nulle.
    assert!((12..18).all(|i| plain[i][0] == 0.0));
    assert!((12..18).any(|i| mixed[i][0] != 0.0));
    assert!(
        (0..18).all(|i| plain[i][2] == mixed[i][2]),
        "sous-bandes 2 et suivantes inchangées"
    );

    // Bloc court mixte : deux sous-bandes longues, puis IMDCT courtes à partir du recouvrement.
    let (mixed_output, _) = run(GranuleChannel {
        mixed: true,
        ..info(BlockType::Short)
    });
    let (short_output, _) = run(info(BlockType::Short));
    let (long_output, _) = run(info(BlockType::Long));
    for i in 0..18 {
        assert_eq!(mixed_output[32 * i], long_output[32 * i]);
        assert_eq!(mixed_output[32 * i + 1], long_output[32 * i + 1]);
        assert_eq!(mixed_output[32 * i + 2], short_output[32 * i + 2]);
        assert_eq!(mixed_output[32 * i + 3], short_output[32 * i + 3]);
    }
}

#[test]
fn whole_granule_matches_a_subband_by_subband_reference() {
    let tables = &*TABLES;
    let mut lines: [f32; 576] = noise(576, 3).try_into().unwrap();
    lines[400..].fill(0.0);
    let previous = noise(576, 13);
    let mut overlap = [[0f32; 32]; 18];
    for sb in 0..32 {
        for i in 0..18 {
            overlap[i][sb] = previous[18 * sb + i];
        }
    }
    let mut output = [0f32; 576];
    hybrid_synthesis(
        &info(BlockType::Long),
        &lines,
        400,
        &mut overlap,
        &mut output,
        tables,
    );

    // Référence : anti-repliement sur les raies, IMDCT et inversion de fréquence par sous-bande.
    let mut reference: Vec<f64> = lines.iter().map(|&value| f64::from(value)).collect();
    for boundary in 1..32 {
        for i in 0..8 {
            let (low, high) = (
                reference[18 * boundary - 1 - i],
                reference[18 * boundary + i],
            );
            let (cs, ca) = (
                f64::from(tables.antialias_cs[i]),
                f64::from(tables.antialias_ca[i]),
            );
            reference[18 * boundary - 1 - i] = low * cs - high * ca;
            reference[18 * boundary + i] = high * cs + low * ca;
        }
    }
    for sb in 0..32 {
        let input: Vec<f32> = reference[18 * sb..18 * sb + 18]
            .iter()
            .map(|&value| value as f32)
            .collect();
        let full = imdct_definition(&input, 36);
        for t in 0..18 {
            let mut expected =
                f64::from(previous[18 * sb + t]) + full[t] * f64::from(tables.window_long[0][t]);
            if sb % 2 == 1 && t % 2 == 1 {
                expected = -expected;
            }
            let value = f64::from(output[32 * t + sb]);
            assert!(
                (value - expected).abs() < 5e-5,
                "sous-bande {sb}, instant {t} : {value} au lieu de {expected}"
            );
        }
    }
}

#[test]
fn reorders_short_windows() {
    let header = FrameHeader::parse(0xFFFB_9064).unwrap();
    let mut samples = [0f32; 576];
    for (index, value) in samples.iter_mut().enumerate() {
        *value = index as f32 + 1.0;
    }
    let block = GranuleChannel {
        rzero: 576,
        ..info(BlockType::Short)
    };
    assert_eq!(reorder_short(&header, &block, &mut samples), 576);
    // Première bande à 44,1 kHz : 4 raies par fenêtre, fenêtres en 0, 4 et 8.
    assert_eq!(&samples[..6], &[1.0, 5.0, 9.0, 2.0, 6.0, 10.0]);
    // Dernière bande (56 raies par fenêtre, à partir de 3 × 136 = 408).
    assert_eq!(&samples[408..411], &[409.0, 465.0, 521.0]);
}
