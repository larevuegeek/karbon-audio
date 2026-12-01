//! Modèle psychoacoustique simple, par bande de facteur d'échelle : le bruit de
//! quantification qu'une bande peut recevoir sans être entendu.
//!
//! - chaque bande masque, moins un rapport signal/masque (SMR) plus grand pour un son
//!   tonal (planéité spectrale faible) que pour un bruit (Johnston) ;
//! - ce masquage s'étale sur les bandes voisines selon la fonction de Schroeder (en barks :
//!   environ -25 dB/bark vers le grave, -10 dB/bark vers l'aigu) ; il couvre notamment la
//!   fuite spectrale de la MDCT autour d'une raie forte ;
//! - seuil absolu d'audition (Terhardt), pleine échelle 16 bits prise à 96 dB SPL.

/// Seuils de bruit (énergie) des bandes `0..max_band` d'une fenêtre.
/// `spectrum` : coefficients de la fenêtre ; `bands` : débuts des bandes, puis la fin.
pub(super) fn band_thresholds(spectrum: &[f32], bands: &[u16], max_band: usize, sample_rate: u32, out: &mut Vec<f32>) {
    out.clear();
    let window = spectrum.len();
    let bin_hz = sample_rate as f32 / (2 * window) as f32;
    // Énergie d'un sinus pleine échelle dans ce domaine (MDCT à l'échelle 16 bits).
    let full_scale = (window as f32 * 32768.0).powi(2);

    // Par bande : largeur, position en barks, densité masquante (énergie par coefficient
    // moins le SMR), seuil d'audition.
    let mut maskers: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(max_band);
    for band in 0..max_band {
        let (start, end) = (usize::from(bands[band]), usize::from(bands[band + 1]));
        let values = &spectrum[start..end];
        let width = values.len() as f32;
        let energy: f32 = values.iter().map(|value| value * value).sum();
        let (low_hz, high_hz) = (start as f32 * bin_hz, end as f32 * bin_hz);
        let hearing = full_scale * db_to_power(absolute_threshold_db(low_hz).min(absolute_threshold_db(high_hz)) - 96.0);
        let masking = if energy > 0.0 {
            // Tonalité sur au moins 16 coefficients : dans une bande étroite (graves), la
            // fuite d'une raie pure paraîtrait plate.
            let middle = (start + end) / 2;
            let reach = ((end - start) / 2).max(8);
            let neighbourhood = &spectrum[middle.saturating_sub(reach)..(middle + reach).min(window)];
            let tonality = tonality(neighbourhood, neighbourhood.iter().map(|value| value * value).sum());
            let bark = bark(0.5 * (low_hz + high_hz));
            let smr_db = tonality * (18.0 + 0.4 * bark) + (1.0 - tonality) * 6.0;
            energy / width * db_to_power(-smr_db)
        } else {
            0.0
        };
        maskers.push((width, bark(0.5 * (low_hz + high_hz)), masking, hearing));
    }

    for &(width, bark, _, hearing) in &maskers {
        let density: f32 = maskers
            .iter()
            .filter(|masker| masker.2 > 0.0)
            .map(|&(_, masker_bark, masking, _)| {
                let spread = spreading_db(bark - masker_bark);
                if spread < -60.0 { 0.0 } else { masking * db_to_power(spread) }
            })
            .sum();
        out.push((density * width).max(hearing));
    }
}

/// Fonction d'étalement de Schroeder : atténuation (dB) du masquage à `distance` barks
/// au-dessus (positive) ou au-dessous (négative) du masqueur. 0 dB en son centre.
fn spreading_db(distance: f32) -> f32 {
    let shifted = distance + 0.474;
    15.81 + 7.5 * shifted - 17.5 * (1.0 + shifted * shifted).sqrt()
}

fn db_to_power(db: f32) -> f32 {
    10f32.powf(db / 10.0)
}

/// Tonalité de 0 (bruit) à 1 (raie pure), d'après la planéité spectrale de la bande.
fn tonality(values: &[f32], energy: f32) -> f32 {
    if values.len() < 2 {
        return 0.5;
    }
    let count = values.len() as f32;
    let floor = energy / count * 1e-6 + 1e-12;
    let log_mean = values.iter().map(|value| (value * value + floor).ln()).sum::<f32>() / count;
    let arithmetic = energy / count + floor;
    let flatness_db = 10.0 * (log_mean.exp() / arithmetic).log10();
    (flatness_db / -25.0).clamp(0.0, 1.0)
}

fn bark(hz: f32) -> f32 {
    13.0 * (0.00076 * hz).atan() + 3.5 * (hz / 7500.0).powi(2).atan()
}

/// Seuil absolu d'audition en dB SPL (Terhardt), borné à 60 dB : au-delà, l'aigu
/// discret disparaîtrait d'office, même à haut débit.
fn absolute_threshold_db(hz: f32) -> f32 {
    let khz = hz.max(20.0) / 1000.0;
    let db = 3.64 * khz.powf(-0.8) - 6.5 * (-0.6 * (khz - 3.3).powi(2)).exp() + 1e-3 * khz.powi(4);
    db.min(60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pure_tone_is_tonal_and_noise_is_not() {
        let mut tone = vec![0.0f32; 16];
        tone[5] = 1000.0;
        assert!(tonality(&tone, 1e6) > 0.9);

        let noise: Vec<f32> = (0..16).map(|n| if n % 2 == 0 { 900.0 } else { -1100.0 }).collect();
        let energy = noise.iter().map(|v| v * v).sum();
        assert!(tonality(&noise, energy) < 0.1);
    }

    #[test]
    fn masking_spreads_further_upwards_than_downwards() {
        assert!(spreading_db(0.0).abs() < 0.1);
        assert!(spreading_db(2.0) > spreading_db(-2.0));
        assert!(spreading_db(-3.0) < -40.0);
    }

    #[test]
    fn hearing_is_most_sensitive_around_3_khz() {
        assert!(absolute_threshold_db(3300.0) < absolute_threshold_db(100.0));
        assert!(absolute_threshold_db(3300.0) < absolute_threshold_db(15000.0));
    }
}
