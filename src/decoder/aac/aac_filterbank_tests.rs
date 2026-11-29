use super::*;

/// MDCT directe de la norme (codeur) : X[k] = 2 Σ z[n] cos(2π/N (n + n0)(k + 1/2)).
fn mdct(block: &[f64]) -> Vec<f32> {
    let n = block.len();
    let m = n / 2;
    let n0 = (m as f64 + 1.0) / 2.0;
    (0..m)
        .map(|k| {
            block
                .iter()
                .enumerate()
                .map(|(index, &value)| {
                    value * (2.0 * PI / n as f64 * (index as f64 + n0) * (k as f64 + 0.5)).cos()
                })
                .sum::<f64>() as f32
                * 2.0
        })
        .collect()
}

fn windowed(samples: &[f64], rise: &[f32], fall: &[f32]) -> Vec<f64> {
    let half = rise.len();
    samples
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            value * f64::from(if index < half { rise[index] } else { fall[index - half] })
        })
        .collect()
}

/// Analyse puis synthèse d'un signal sur toutes les transitions de fenêtres : la sortie doit
/// reproduire l'entrée avec une trame de retard (annulation du repliement temporel).
fn check_reconstruction(frame_length: usize) {
    let bank = filterbank(frame_length);
    let m = frame_length;
    let short = m / 8;
    let edge = (m - short) / 2;
    let sequences = [ONLY_LONG, LONG_START, EIGHT_SHORT, EIGHT_SHORT, LONG_STOP, ONLY_LONG, LONG_START, EIGHT_SHORT, LONG_STOP];
    let shapes = [false, true, true, false, true, false, false, true, false];
    let frames = sequences.len();
    let signal: Vec<f64> = (0..(frames + 1) * m)
        .map(|index| {
            let t = index as f64;
            0.5 * (t * 0.013).sin() + 0.25 * (t * 0.31).cos() + if index % 997 == 0 { 0.2 } else { 0.0 }
        })
        .collect();
    // Bloc de la trame t : échantillons [(t - 1)·M, (t + 1)·M), nuls avant le début.
    let block = |frame: usize| -> Vec<f64> {
        (0..2 * m)
            .map(|index| {
                let position = (frame * m + index) as isize - m as isize;
                if position < 0 { 0.0 } else { signal[position as usize] * 32768.0 }
            })
            .collect()
    };
    let mut overlap = vec![0.0f32; m];
    let mut output = vec![0.0f32; m];
    let mut buffers = SynthesisBuffers::new(m);
    let mut previous_shape = false;
    for frame in 0..frames {
        let sequence = sequences[frame];
        let current = &bank.shapes[usize::from(shapes[frame])];
        let previous = &bank.shapes[usize::from(previous_shape)];
        let samples = block(frame);
        let coefficients = if sequence == EIGHT_SHORT {
            let mut coefficients = Vec::with_capacity(m);
            for window in 0..8 {
                let start = edge + window * short;
                let rise = if window == 0 { &previous.short_rise } else { &current.short_rise };
                coefficients.extend(mdct(&windowed(&samples[start..start + 2 * short], rise, &current.short_fall)));
            }
            coefficients
        } else {
            let rise = if sequence == LONG_STOP { &previous.stop_rise } else { &previous.long_rise };
            let fall = if sequence == LONG_START { &current.start_fall } else { &current.long_fall };
            mdct(&windowed(&samples, rise, fall))
        };
        bank.synthesize(&coefficients, sequence, shapes[frame], previous_shape, &mut overlap, &mut output, &mut buffers);
        previous_shape = shapes[frame];
        if frame == 0 {
            continue;
        }
        for (index, &value) in output.iter().enumerate() {
            let expected = signal[(frame - 1) * m + index];
            assert!(
                (f64::from(value) - expected).abs() < 2e-5,
                "trame {frame} ({sequence}), échantillon {index} : {value} au lieu de {expected}"
            );
        }
    }
}

#[test]
fn reconstructs_signal_across_window_transitions_1024() {
    check_reconstruction(1024);
}

#[test]
fn reconstructs_signal_across_window_transitions_960() {
    check_reconstruction(960);
}

#[test]
fn windows_satisfy_princen_bradley() {
    for frame_length in [1024, 960] {
        let bank = filterbank(frame_length);
        for shape in &bank.shapes {
            for rise in [&shape.long_rise, &shape.short_rise] {
                // w[n]² + w[L - 1 - n]² = 1 : condition de reconstruction parfaite.
                for (index, value) in rise.iter().enumerate() {
                    let mirror = rise[rise.len() - 1 - index];
                    assert!((value * value + mirror * mirror - 1.0).abs() < 1e-5);
                }
            }
        }
    }
}
