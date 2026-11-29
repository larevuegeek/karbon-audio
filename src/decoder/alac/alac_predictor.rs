//! Prédiction adaptative d'ALAC (unpc_block d'Apple), en place : résidus → échantillons.
//! L'arithmétique reproduit celle de la référence en C : entiers 32 bits qui débordent,
//! coefficients sur 16 bits, résultat ramené à `bits` bits signés.

/// Largeur maximale sans débordement possible dans l'adaptation : résidus < 2^27 (préfixe
/// ≤ 8, k ≤ 23), écarts < 2^25, somme des pas ≤ 36 × 2^25.
const NARROW_BITS: u32 = 25;

/// Ordre réservé : simple intégration du premier ordre.
pub(super) const FIRST_ORDER: usize = 31;

#[inline(always)]
fn clip(value: i32, unused_bits: u32) -> i32 {
    (value << unused_bits) >> unused_bits
}

/// Intègre le signal : chaque échantillon ajoute le précédent.
pub(super) fn integrate(samples: &mut [i32], bits: u32) {
    let unused = 32 - bits;
    for index in 1..samples.len() {
        samples[index] = clip(samples[index].wrapping_add(samples[index - 1]), unused);
    }
}

/// Reconstruit les échantillons d'un canal ; `coefs` évolue au fil du signal.
pub(super) fn unpredict(samples: &mut [i32], coefs: &mut [i16], shift: u32, bits: u32) {
    match coefs.len() {
        0 => {}
        FIRST_ORDER => integrate(samples, bits),
        // Ordres usuels de l'encodeur Apple : coefficients en registres, boucles déroulées.
        4 if bits <= NARROW_BITS => fixed_fir::<4, true>(samples, coefs, shift, bits),
        8 if bits <= NARROW_BITS => fixed_fir::<8, true>(samples, coefs, shift, bits),
        4 => fixed_fir::<4, false>(samples, coefs, shift, bits),
        8 => fixed_fir::<8, false>(samples, coefs, shift, bits),
        order => adaptive_fir(samples, coefs, order, shift, bits),
    }
}

#[inline(always)]
fn adaptive_fir(samples: &mut [i32], coefs: &mut [i16], order: usize, shift: u32, bits: u32) {
    let coefs = &mut coefs[..order];
    let unused = 32 - bits;
    let len = samples.len();
    // Amorce : intégration simple des `order` premiers échantillons.
    for index in 1..len.min(order + 1) {
        samples[index] = clip(samples[index].wrapping_add(samples[index - 1]), unused);
    }
    let rounding = (1i32 << shift) >> 1;
    for index in order + 1..len {
        let (history, rest) = samples.split_at_mut(index);
        // `window` : du plus ancien au plus récent ; `top` le précède.
        let window = &history[index - order..];
        let top = history[index - order - 1];
        let mut sum = 0i32;
        for (coef, &sample) in coefs.iter().zip(window.iter().rev()) {
            sum = sum.wrapping_add(i32::from(*coef).wrapping_mul(sample.wrapping_sub(top)));
        }
        let residual = rest[0];
        rest[0] = clip(
            residual
                .wrapping_add(top)
                .wrapping_add(sum.wrapping_add(rounding) >> shift),
            unused,
        );
        // Adaptation : du coefficient le plus ancien au plus récent, jusqu'à épuiser le résidu.
        if residual > 0 {
            let mut remaining = residual;
            for (weight, (coef, &sample)) in coefs.iter_mut().rev().zip(window).enumerate() {
                let delta = top.wrapping_sub(sample);
                let sign = delta.signum();
                *coef = coef.wrapping_sub(sign as i16);
                remaining = remaining.wrapping_sub(
                    (weight as i32 + 1).wrapping_mul(sign.wrapping_mul(delta) >> shift),
                );
                if remaining <= 0 {
                    break;
                }
            }
        } else if residual < 0 {
            let mut remaining = residual;
            for (weight, (coef, &sample)) in coefs.iter_mut().rev().zip(window).enumerate() {
                let delta = top.wrapping_sub(sample);
                let sign = delta.signum();
                *coef = coef.wrapping_add(sign as i16);
                remaining = remaining.wrapping_sub(
                    (weight as i32 + 1)
                        .wrapping_mul(sign.wrapping_neg().wrapping_mul(delta) >> shift),
                );
                if remaining >= 0 {
                    break;
                }
            }
        }
    }
}

/// Même calcul qu'`adaptive_fir` pour un ordre connu à la compilation. `NARROW` : largeur
/// d'au plus `NARROW_BITS`, aucun débordement possible ; résidus positifs et négatifs suivent
/// alors le même chemin (valeurs absolues, arrondi par excès pour les négatifs), ce qui
/// supprime un branchement imprévisible par échantillon.
fn fixed_fir<const N: usize, const NARROW: bool>(
    samples: &mut [i32],
    coefs: &mut [i16],
    shift: u32,
    bits: u32,
) {
    let unused = 32 - bits;
    let len = samples.len();
    for index in 1..len.min(N + 1) {
        samples[index] = clip(samples[index].wrapping_add(samples[index - 1]), unused);
    }
    if len <= N + 1 {
        return;
    }
    // `c[k]` pondère l'échantillon `index - 1 - k` ; valeurs 16 bits conservées en i32.
    let mut c = [0i32; N];
    for (target, &coef) in c.iter_mut().zip(coefs.iter()) {
        *target = i32::from(coef);
    }
    let rounding = (1i32 << shift) >> 1;
    // Derniers échantillons gardés en registres : `history[k]` = échantillon `index - 1 - k`.
    let mut history = [0i32; N];
    for (k, value) in history.iter_mut().enumerate() {
        *value = samples[N - k];
    }
    for index in N + 1..len {
        let top = samples[index - N - 1];
        let mut delta = [0i32; N];
        let mut sum = rounding;
        for k in (0..N).rev() {
            delta[k] = top.wrapping_sub(history[k]);
            sum = sum.wrapping_sub(c[k].wrapping_mul(delta[k]));
        }
        let residual = samples[index];
        let value = clip(
            residual.wrapping_add(top).wrapping_add(sum >> shift),
            unused,
        );
        samples[index] = value;
        for k in (1..N).rev() {
            history[k] = history[k - 1];
        }
        history[0] = value;
        if NARROW {
            if residual != 0 {
                // Résidu négatif : symétrique, avec ⌈|d| / 2^shift⌉ au lieu de ⌊d / 2^shift⌋.
                let negative = residual >> 31;
                let bias = ((1i32 << shift) - 1) & negative;
                let mut remaining = (residual ^ negative) - negative;
                for k in (0..N).rev() {
                    let d = delta[k];
                    c[k] = i32::from((c[k] - ((d.signum() ^ negative) - negative)) as i16);
                    remaining -= (N - k) as i32 * (((d ^ (d >> 31)) - (d >> 31) + bias) >> shift);
                    if remaining <= 0 {
                        break;
                    }
                }
            }
            continue;
        }
        if residual > 0 {
            let mut remaining = residual;
            for k in (0..N).rev() {
                let sign = delta[k].signum();
                c[k] = i32::from((c[k] - sign) as i16);
                remaining = remaining.wrapping_sub(
                    ((N - k) as i32).wrapping_mul(sign.wrapping_mul(delta[k]) >> shift),
                );
                if remaining <= 0 {
                    break;
                }
            }
        } else if residual < 0 {
            let mut remaining = residual;
            for k in (0..N).rev() {
                let sign = delta[k].signum();
                c[k] = i32::from((c[k] + sign) as i16);
                remaining = remaining.wrapping_sub(
                    ((N - k) as i32)
                        .wrapping_mul(sign.wrapping_neg().wrapping_mul(delta[k]) >> shift),
                );
                if remaining >= 0 {
                    break;
                }
            }
        }
    }
    for (coef, &value) in coefs.iter_mut().zip(c.iter()) {
        *coef = value as i16;
    }
}
