//! Analyse LPC de l'encodeur FLAC : fenêtre, autocorrélation, Levinson-Durbin et
//! quantification des coefficients (même démarche que libFLAC, sans son code).

pub(crate) const MAX_LPC_ORDER: usize = 32;

/// Fenêtre de Tukey (cosinus sur les bords), `alpha` = part de la fenêtre arrondie.
pub(crate) fn tukey_window(length: usize, alpha: f64) -> Vec<f64> {
    let mut window = vec![1.0; length];
    if length < 2 {
        return window;
    }
    let taper = ((alpha * (length - 1) as f64) / 2.0).floor() as usize;
    for index in 0..taper.min(length / 2) {
        let value = 0.5
            * (1.0 - (std::f64::consts::PI * index as f64 / taper as f64).cos());
        window[index] = value;
        window[length - 1 - index] = value;
    }
    window
}

/// Autocorrélation du signal fenêtré pour les décalages 0 à `max_lag`.
pub(crate) fn autocorrelation(
    samples: &[i32],
    window: &[f64],
    max_lag: usize,
    scratch: &mut Vec<f64>,
    output: &mut [f64],
) {
    scratch.clear();
    scratch.extend(samples.iter().zip(window).map(|(&sample, &weight)| f64::from(sample) * weight));
    for lag in 0..=max_lag {
        let mut sum = 0.0;
        for index in lag..scratch.len() {
            sum += scratch[index] * scratch[index - lag];
        }
        output[lag] = sum;
    }
}

/// Levinson-Durbin : coefficients de chaque ordre 1..=max_order et erreur résiduelle.
/// `coefficients[order - 1][..order]`, convention s[n] ≈ Σ c[j] · s[n - 1 - j].
pub(crate) fn levinson(
    autocorrelation: &[f64],
    max_order: usize,
    coefficients: &mut [[f64; MAX_LPC_ORDER]],
    errors: &mut [f64],
) -> usize {
    let mut current = [0.0f64; MAX_LPC_ORDER];
    let mut error = autocorrelation[0];
    if error <= 0.0 {
        return 0;
    }
    for order in 0..max_order {
        let mut reflection = -autocorrelation[order + 1];
        for index in 0..order {
            reflection -= current[index] * autocorrelation[order - index];
        }
        reflection /= error;
        let previous = current;
        current[order] = reflection;
        for index in 0..order {
            current[index] = previous[index] + reflection * previous[order - 1 - index];
        }
        error *= 1.0 - reflection * reflection;
        for index in 0..=order {
            // Signe inversé : prédiction et non filtre d'erreur.
            coefficients[order][index] = -current[index];
        }
        errors[order] = error;
        if error <= 0.0 {
            return order + 1;
        }
    }
    max_order
}

/// Quantifie les coefficients sur `precision` bits signés ; renvoie le décalage.
/// L'erreur d'arrondi est reportée sur le coefficient suivant (comme libFLAC).
pub(crate) fn quantize(
    coefficients: &[f64],
    precision: u32,
    output: &mut [i32],
) -> Option<u32> {
    let maximum = coefficients.iter().fold(0.0f64, |max, &value| max.max(value.abs()));
    if maximum <= 0.0 || !maximum.is_finite() {
        return None;
    }
    let limit = (1i32 << (precision - 1)) - 1;
    // Décalage tel que le plus grand coefficient tienne dans `precision` bits.
    let log2 = maximum.log2().floor() as i32 + 1;
    let shift = (precision as i32 - 1 - log2).clamp(0, 15) as u32;
    let scale = f64::from(1u32 << shift);
    let mut error = 0.0;
    for (target, &value) in output.iter_mut().zip(coefficients) {
        error += value * scale;
        let rounded = error.round().clamp(-f64::from(limit) - 1.0, f64::from(limit));
        *target = rounded as i32;
        error -= rounded;
    }
    Some(shift)
}
