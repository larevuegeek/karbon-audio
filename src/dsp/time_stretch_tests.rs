use super::*;

/// Une sinusoïde stéréo à 440 Hz, en continu.
fn tone(rate: u32) -> impl FnMut(&mut [f32]) -> usize {
    let mut t = 0usize;
    move |buf: &mut [f32]| {
        for frame in buf.chunks_mut(2) {
            let v = (std::f64::consts::TAU * 440.0 * t as f64 / rate as f64).sin() as f32 * 0.5;
            frame.fill(v);
            t += 1;
        }
        buf.len()
    }
}

/// Fréquence estimée par les passages à zéro.
fn frequency(samples: &[f32], rate: u32) -> f64 {
    let mono: Vec<f32> = samples.chunks(2).map(|f| f[0]).collect();
    let crossings = mono.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    crossings as f64 * rate as f64 / mono.len() as f64
}

#[test]
fn faster_keeps_the_pitch_and_consumes_more() {
    let rate = 48_000;
    for speed in [1.5f32, 2.0, 0.75] {
        let mut st = TimeStretcher::new(rate, 2);
        let mut consumed = 0usize;
        let mut src = tone(rate);
        let mut out = vec![0.0f32; 4800 * 2];
        let mut all = Vec::new();
        for _ in 0..20 {
            let n = st.process(&mut out, speed, |b| {
                let n = src(b);
                consumed += n;
                n
            });
            assert_eq!(n, out.len());
            all.extend_from_slice(&out);
        }
        // Hauteur gardée (après la mise en route).
        let f = frequency(&all[4800 * 2..], rate);
        assert!((f - 440.0).abs() < 10.0, "vitesse {speed} : {f} Hz");
        // Rythme : la source avance `speed` fois plus vite que la sortie.
        let ratio = consumed as f64 / all.len() as f64;
        assert!((ratio - speed as f64).abs() < 0.08, "vitesse {speed} : rapport {ratio}");
    }
}

#[test]
fn steady_level_and_end_of_source() {
    let rate = 44_100;
    let mut st = TimeStretcher::new(rate, 2);
    let mut src = tone(rate);
    let mut out = vec![0.0f32; 4410 * 2];
    let mut all = Vec::new();
    for _ in 0..10 {
        st.process(&mut out, 1.25, &mut src);
        all.extend_from_slice(&out);
    }
    // Niveau constant (fenêtres de Hann à moitié chevauchées) : pas de creux ni de bosse.
    let peak = all[8820 * 2..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - 0.5).abs() < 0.06, "crête {peak}");
    // Source épuisée : rendu partiel puis silence, sans panique.
    let mut left = 3000usize;
    let n = st.process(&mut out, 1.25, |b| {
        let n = b.len().min(left);
        left -= n;
        b[..n].fill(0.1);
        n
    });
    assert!(n < out.len());
    st.reset();
    assert_eq!(st.process(&mut out, 1.25, |_| 0), 0);
}

#[test]
fn normal_speed_is_recognised() {
    assert!(is_normal_speed(1.0) && is_normal_speed(1.005));
    assert!(!is_normal_speed(1.25) && !is_normal_speed(MIN_SPEED));
}
