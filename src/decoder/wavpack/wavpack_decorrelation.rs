//! Passes de décorrélation WavPack : chaque passe ajoute au résidu une prédiction pondérée
//! (poids adaptatif sur 10 bits de fraction) tirée de l'échantillon reconstruit `term`
//! positions plus tôt (1 à 8), d'une extrapolation des deux précédents (17, 18) ou, en
//! stéréo, de l'autre canal (−1 à −3). Les passes s'appliquent dans l'ordre inverse de leur
//! rang dans le fichier, tour à tour sur des tranches de `CHUNK` échantillons : résultat
//! identique au traitement échantillon par échantillon, boucles simples, et le processeur
//! enchaîne la passe suivante pendant que s'achève la précédente (les termes 17 et 18 sont
//! des chaînes de dépendances strictes).

use crate::decoder::invalid_data;
use std::io;

/// Historique maximal d'une passe (terme 8).
const MAX_TERM: usize = 8;
/// Échantillons par canal d'une tranche.
const CHUNK: usize = 128;
pub(crate) const MAX_PASSES: usize = 16;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DecorrPass {
    pub term: i32,
    pub delta: i32,
    pub weight_a: i32,
    pub weight_b: i32,
    /// Échantillons reconstruits précédant la tranche, du plus ancien au plus récent pour les
    /// termes 1 à 8 ; le plus récent en tête pour les termes 17 et 18.
    pub samples_a: [i32; MAX_TERM],
    pub samples_b: [i32; MAX_TERM],
}

impl DecorrPass {
    /// Terme et pas d'adaptation d'un octet de `ID_DECORR_TERMS`.
    pub(crate) fn from_byte(byte: u8, stereo: bool) -> io::Result<Self> {
        let term = i32::from(byte & 0x1F) - 5;
        let valid = matches!(term, 1..=8 | 17 | 18) || (stereo && matches!(term, -3..=-1));
        if !valid {
            return Err(invalid_data("Terme de décorrélation WavPack invalide"));
        }
        Ok(Self { term, delta: i32::from(byte >> 5), ..Self::default() })
    }
}

/// Prédiction pondérée, arrondie.
#[inline(always)]
fn apply_weight(weight: i32, sample: i32) -> i32 {
    ((i64::from(weight) * i64::from(sample) + 512) >> 10) as i32
}

/// Poids des termes positifs : rapproché du signe commun de la prédiction et du résidu.
/// Sans branche : le signe du produit est aléatoire, un saut serait mal prédit.
#[inline(always)]
fn update_weight(weight: &mut i32, delta: i32, source: i32, residual: i32) {
    let step = (((source ^ residual) >> 31) | 1).wrapping_mul(delta);
    let active = source != 0 && residual != 0;
    *weight = weight.wrapping_add(if active { step } else { 0 });
}

/// Poids des termes négatifs, bornés à ±1024.
#[inline(always)]
fn update_weight_clip(weight: &mut i32, delta: i32, source: i32, residual: i32) {
    if source != 0 && residual != 0 {
        *weight = if (source ^ residual) < 0 { (*weight - delta).max(-1024) } else { (*weight + delta).min(1024) };
    }
}

/// Extrapolation des termes 17 (linéaire) et 18 (amortie).
#[inline(always)]
fn extrapolate<const TERM: i32>(last: i32, before: i32) -> i32 {
    if TERM == 17 {
        last.wrapping_mul(2).wrapping_sub(before)
    } else {
        last.wrapping_mul(3).wrapping_sub(before) >> 1
    }
}

/// Une étape de prédiction : renvoie l'échantillon reconstruit et fait évoluer le poids.
#[inline(always)]
fn predict(weight: &mut i32, delta: i32, source: i32, residual: i32) -> i32 {
    let value = residual.wrapping_add(apply_weight(*weight, source));
    update_weight(weight, delta, source, residual);
    value
}

/// Termes 17 et 18 d'un canal mono.
fn mono_extrapolated<const TERM: i32>(pass: &mut DecorrPass, samples: &mut [i32]) {
    let (delta, mut weight) = (pass.delta, pass.weight_a);
    let (mut last, mut before) = (pass.samples_a[0], pass.samples_a[1]);
    for sample in samples {
        let value = predict(&mut weight, delta, extrapolate::<TERM>(last, before), *sample);
        before = last;
        last = value;
        *sample = value;
    }
    pass.weight_a = weight;
    pass.samples_a[0] = last;
    pass.samples_a[1] = before;
}

/// Termes 1 à 8 d'un canal mono : la source est l'échantillon reconstruit `term` rangs plus tôt.
fn mono_delayed(pass: &mut DecorrPass, samples: &mut [i32]) {
    let (delta, mut weight) = (pass.delta, pass.weight_a);
    let term = pass.term as usize;
    let head = term.min(samples.len());
    for index in 0..head {
        samples[index] = predict(&mut weight, delta, pass.samples_a[index], samples[index]);
    }
    for index in head..samples.len() {
        samples[index] = predict(&mut weight, delta, samples[index - term], samples[index]);
    }
    pass.weight_a = weight;
    keep_history(&mut pass.samples_a, term, samples.iter().copied());
}

/// Termes 17 et 18 d'un bloc stéréo : les deux canaux avancent ensemble (chaînes de calcul
/// indépendantes, exécutées en parallèle par le processeur).
fn stereo_extrapolated<const TERM: i32>(pass: &mut DecorrPass, samples: &mut [i32]) {
    let delta = pass.delta;
    let (mut weight_a, mut weight_b) = (pass.weight_a, pass.weight_b);
    let (mut last_a, mut before_a) = (pass.samples_a[0], pass.samples_a[1]);
    let (mut last_b, mut before_b) = (pass.samples_b[0], pass.samples_b[1]);
    for frame in samples.as_chunks_mut::<2>().0 {
        let a = predict(&mut weight_a, delta, extrapolate::<TERM>(last_a, before_a), frame[0]);
        let b = predict(&mut weight_b, delta, extrapolate::<TERM>(last_b, before_b), frame[1]);
        before_a = last_a;
        last_a = a;
        before_b = last_b;
        last_b = b;
        frame[0] = a;
        frame[1] = b;
    }
    pass.weight_a = weight_a;
    pass.weight_b = weight_b;
    pass.samples_a[..2].copy_from_slice(&[last_a, before_a]);
    pass.samples_b[..2].copy_from_slice(&[last_b, before_b]);
}

/// Termes 1 à 8 d'un bloc stéréo entrelacé.
fn stereo_delayed(pass: &mut DecorrPass, samples: &mut [i32]) {
    let delta = pass.delta;
    let (mut weight_a, mut weight_b) = (pass.weight_a, pass.weight_b);
    let term = pass.term as usize;
    let frames = samples.len() / 2;
    let head = term.min(frames);
    for index in 0..head {
        samples[2 * index] = predict(&mut weight_a, delta, pass.samples_a[index], samples[2 * index]);
        samples[2 * index + 1] = predict(&mut weight_b, delta, pass.samples_b[index], samples[2 * index + 1]);
    }
    let distance = 2 * term;
    for index in head..frames {
        let position = 2 * index;
        let a = predict(&mut weight_a, delta, samples[position - distance], samples[position]);
        let b = predict(&mut weight_b, delta, samples[position + 1 - distance], samples[position + 1]);
        samples[position] = a;
        samples[position + 1] = b;
    }
    pass.weight_a = weight_a;
    pass.weight_b = weight_b;
    keep_history(&mut pass.samples_a, term, samples.iter().step_by(2).copied());
    keep_history(&mut pass.samples_b, term, samples.iter().skip(1).step_by(2).copied());
}

/// Les `term` dernières sorties d'un canal deviennent l'historique de la tranche suivante.
fn keep_history(history: &mut [i32; MAX_TERM], term: usize, outputs: impl ExactSizeIterator<Item = i32>) {
    let count = outputs.len();
    if count >= term {
        for (slot, value) in history[..term].iter_mut().zip(outputs.skip(count - term)) {
            *slot = value;
        }
    } else {
        history.copy_within(count..term, 0);
        for (slot, value) in history[term - count..term].iter_mut().zip(outputs) {
            *slot = value;
        }
    }
}

/// Passes d'un bloc mono.
pub(crate) fn decorrelate_mono(passes: &mut [DecorrPass], samples: &mut [i32]) {
    for chunk in samples.chunks_mut(CHUNK) {
        for pass in passes.iter_mut() {
            match pass.term {
                17 => mono_extrapolated::<17>(pass, chunk),
                18 => mono_extrapolated::<18>(pass, chunk),
                _ => mono_delayed(pass, chunk),
            }
        }
    }
}

/// Passes d'un bloc stéréo entrelacé (gauche, droite).
pub(crate) fn decorrelate_stereo(passes: &mut [DecorrPass], samples: &mut [i32]) {
    for chunk in samples.chunks_mut(2 * CHUNK) {
        for pass in passes.iter_mut() {
            match pass.term {
                17 => stereo_extrapolated::<17>(pass, chunk),
                18 => stereo_extrapolated::<18>(pass, chunk),
                1..=8 => stereo_delayed(pass, chunk),
                _ => cross_pass(pass, chunk),
            }
        }
    }
}

/// Termes négatifs : chaque canal est prédit par l'autre.
fn cross_pass(pass: &mut DecorrPass, samples: &mut [i32]) {
    let delta = pass.delta;
    let (mut weight_a, mut weight_b) = (pass.weight_a, pass.weight_b);
    let (mut last_a, mut last_b) = (pass.samples_a[0], pass.samples_b[0]);
    for frame in samples.as_chunks_mut::<2>().0 {
        let (left, right) = (frame[0], frame[1]);
        match pass.term {
            -1 => {
                let new_left = left.wrapping_add(apply_weight(weight_a, last_a));
                update_weight_clip(&mut weight_a, delta, last_a, left);
                let new_right = right.wrapping_add(apply_weight(weight_b, new_left));
                update_weight_clip(&mut weight_b, delta, new_left, right);
                last_a = new_right;
                frame[0] = new_left;
                frame[1] = new_right;
            }
            -2 => {
                let new_right = right.wrapping_add(apply_weight(weight_b, last_b));
                update_weight_clip(&mut weight_b, delta, last_b, right);
                let new_left = left.wrapping_add(apply_weight(weight_a, new_right));
                update_weight_clip(&mut weight_a, delta, new_right, left);
                last_b = new_left;
                frame[0] = new_left;
                frame[1] = new_right;
            }
            _ => {
                let new_right = right.wrapping_add(apply_weight(weight_b, last_b));
                update_weight_clip(&mut weight_b, delta, last_b, right);
                let source = last_a;
                last_a = new_right;
                let new_left = left.wrapping_add(apply_weight(weight_a, source));
                update_weight_clip(&mut weight_a, delta, source, left);
                last_b = new_left;
                frame[0] = new_left;
                frame[1] = new_right;
            }
        }
    }
    pass.weight_a = weight_a;
    pass.weight_b = weight_b;
    pass.samples_a[0] = last_a;
    pass.samples_b[0] = last_b;
}
