//! Quantification AAC (ISO/IEC 14496-3, 4.6.1.3, inversée) :
//! q = ent(( |x| · 2^(-(sf - 100)/4) )^(3/4) + 0,4054), restitué par q^(4/3) · 2^((sf - 100)/4).
//!
//! Pour chaque bande, on cherche le facteur d'échelle le plus grossier (le moins coûteux)
//! dont le bruit de quantification reste sous le seuil permis par le modèle psychoacoustique.

use std::sync::OnceLock;

/// Plus grande valeur quantifiée (livre à échappement).
pub(super) const MAX_QUANT: i32 = 8191;

/// Facteur d'échelle d'une bande muette (tout se quantifie à zéro).
pub(super) const SILENT: i32 = 255;

/// Arrondi de la norme (4.6.1.3) : légèrement sous 0,5, compense la courbure de |x|^(3/4).
const ROUNDING: f32 = 0.4054;

fn pow43() -> &'static [f32] {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    TABLE.get_or_init(|| (0..=MAX_QUANT).map(|q| (q as f64).powf(4.0 / 3.0) as f32).collect())
}

/// 2^((sf - 100)/4) et 2^(-3(sf - 100)/16) pour sf de 0 à 255.
fn gains() -> &'static [(f32, f32); 256] {
    static TABLE: OnceLock<[(f32, f32); 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|sf| {
            let exponent = sf as f64 - 100.0;
            (2f64.powf(0.25 * exponent) as f32, 2f64.powf(-0.1875 * exponent) as f32)
        })
    })
}

/// Quantifie une bande (amplitudes `magnitudes`, et leurs puissances 3/4 `powered`) avec le
/// facteur `scalefactor` ; écrit les amplitudes quantifiées et rend l'énergie du bruit.
pub(super) fn quantize(magnitudes: &[f32], powered: &[f32], scalefactor: i32, out: &mut [i32]) -> f32 {
    let (gain, inverse) = gains()[scalefactor.clamp(0, 255) as usize];
    let pow43 = pow43();
    let mut noise = 0.0;
    for ((&magnitude, &power), target) in magnitudes.iter().zip(powered).zip(out.iter_mut()) {
        let q = ((power * inverse + ROUNDING) as i32).min(MAX_QUANT);
        let error = magnitude - pow43[q as usize] * gain;
        noise += error * error;
        *target = q;
    }
    noise
}

/// Plus petit facteur d'échelle qui garde toutes les valeurs sous `MAX_QUANT`.
fn finest(largest_power: f32) -> i32 {
    if largest_power <= 0.0 {
        return 0;
    }
    let ratio = f64::from(largest_power) / (f64::from(MAX_QUANT) - f64::from(ROUNDING));
    (100.0 + 16.0 / 3.0 * ratio.log2()).ceil().clamp(0.0, 255.0) as i32
}

/// Facteur d'échelle le plus grossier dont le bruit reste sous `allowed`, ou le plus fin
/// possible si aucun n'y arrive. `scratch` reçoit les valeurs quantifiées de travail.
pub(super) fn search_scalefactor(magnitudes: &[f32], powered: &[f32], allowed: f32, scratch: &mut [i32]) -> i32 {
    let largest = powered.iter().copied().fold(0.0f32, f32::max);
    if largest <= 0.0 {
        return SILENT;
    }
    let mut low = finest(largest);
    let mut high = SILENT;
    if quantize(magnitudes, powered, low, scratch) > allowed {
        return low;
    }
    // Le bruit croît avec le facteur : plus grand facteur encore sous le seuil.
    while low < high {
        let middle = (low + high + 1) / 2;
        if quantize(magnitudes, powered, middle, scratch) <= allowed {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}
