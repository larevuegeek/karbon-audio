//! Extension spectrale E-AC-3 (annexe E § E.2.6) : copie des coefficients basse fréquence
//! dans la zone étendue, filtre coupe-bande aux raccords, mélange avec un bruit d'énergie
//! égale à celle de la bande, mis à l'échelle par les coordonnées SPX.

use super::ac3_dither::Ac3Random;

/// Bandes d'extension spectrale du bloc courant.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct SpxBands {
    /// Premier coefficient copié, premier et dernier (exclu) coefficients synthétisés.
    pub copy_start: usize,
    pub begin: usize,
    pub end: usize,
    pub count: usize,
    pub sizes: [u8; 17],
}

/// Facteurs d'un canal : bruit et signal, coordonnée SPX comprise.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct SpxChannel {
    pub noise: [f32; 17],
    pub signal: [f32; 17],
    /// Code d'atténuation (`spxattencod`), si le filtre est actif pour ce canal.
    pub attenuation: Option<u8>,
}

/// Tableau E.2.12 : atténuations du filtre, 2^(-(j + 1)(code + 1)/15) pour j = 0, 1, 2.
fn attenuation(code: u8, index: usize) -> f32 {
    2f32.powf(-((index + 1) as f32) * (f32::from(code) + 1.0) / 15.0)
}

/// Facteurs de mélange d'une bande (§ E.2.6.4.2.1). Le bruit uniforme sur [-1, 1[ a une
/// variance de 1/3 : son facteur est multiplié par √3 pour obtenir une variance unité.
pub(super) fn blend_factors(bin: usize, size: usize, end: usize, blend: f32) -> (f32, f32) {
    let ratio = ((bin + size / 2) as f32 / end as f32 - blend).clamp(0.0, 1.0);
    ((3.0 * ratio).sqrt(), (1.0 - ratio).sqrt())
}

pub(super) fn apply_spectral_extension(
    bands: &SpxBands,
    channel: &SpxChannel,
    random: &mut Ac3Random,
    coefficients: &mut [f32; 256],
) {
    let mut wrap = [false; 17];
    let mut rms = [0.0f32; 17];
    // Copie, bande par bande, en revenant au début de la zone source si besoin.
    let (copy_start, copy_end) = (bands.copy_start, bands.begin);
    let mut copy = copy_start;
    let mut insert = bands.begin;
    for band in 0..bands.count {
        let size = usize::from(bands.sizes[band]);
        if copy + size > copy_end {
            copy = copy_start;
            wrap[band] = true;
        }
        for _ in 0..size {
            if copy == copy_end {
                copy = copy_start;
            }
            if insert < 256 {
                coefficients[insert] = coefficients[copy];
            }
            insert += 1;
            copy += 1;
        }
    }
    // Énergie RMS des coefficients copiés.
    let mut bin = bands.begin;
    for band in 0..bands.count {
        let size = usize::from(bands.sizes[band]);
        let sum: f32 = coefficients[bin..(bin + size).min(256)]
            .iter()
            .map(|value| value * value)
            .sum();
        rms[band] = (sum / size as f32).sqrt();
        bin += size;
    }
    // Filtre coupe-bande au raccord bande de base / extension et à chaque retour.
    wrap[0] = true;
    if let Some(code) = channel.attenuation {
        let factors = [attenuation(code, 0), attenuation(code, 1), attenuation(code, 2)];
        let mut bin = bands.begin - 2;
        for band in 0..bands.count {
            if wrap[band] && bin + 5 <= 256 {
                for (offset, factor) in [0, 1, 2, 1, 0].into_iter().enumerate() {
                    coefficients[bin + offset] *= factors[factor];
                }
            }
            bin += usize::from(bands.sizes[band]);
        }
    }
    // Mélange avec le bruit et mise à l'échelle.
    let mut bin = bands.begin;
    for band in 0..bands.count {
        let noise = channel.noise[band] * rms[band];
        let signal = channel.signal[band];
        for _ in 0..usize::from(bands.sizes[band]) {
            let value = random.noise() * noise;
            if bin < 256 {
                coefficients[bin] = coefficients[bin] * signal + value;
            }
            bin += 1;
        }
    }
}

#[cfg(test)]
#[path = "eac3_spx_tests.rs"]
mod tests;
