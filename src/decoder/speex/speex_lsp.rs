//! Paires de raies spectrales (LSP) : déquantification par dictionnaires, interpolation entre
//! sous-trames avec écart minimal, puis conversion en coefficients de prédiction linéaire.

use super::speex_bits::SpeexBits;
use super::speex_dsp::spx_cos;
use super::speex_tables::{CDBK_NB, CDBK_NB_HIGH1, CDBK_NB_HIGH2, CDBK_NB_LOW1, CDBK_NB_LOW2, HIGH_LSP_CDBK, HIGH_LSP_CDBK2};

/// Dictionnaire des LSP d'un sous-mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LspQuantizer {
    /// Bande étroite, 30 bits (sous-modes 5 à 7).
    Narrowband,
    /// Bande étroite à bas débit, 18 bits.
    LowBitrate,
    /// Bande haute des modes larges, 12 bits.
    High,
}

/// Ajoute au tampon une partie de dictionnaire divisée par `scale`, en double précision
/// comme les macros `LSP_DIV_*` de libspeex.
fn add(lsp: &mut [f32], codebook: &[i8], index: u32, scale: f64) {
    let entries = &codebook[index as usize * lsp.len()..][..lsp.len()];
    for (value, &entry) in lsp.iter_mut().zip(entries) {
        *value = (f64::from(*value) + scale * f64::from(entry)) as f32;
    }
}

const DIV_256: f64 = 0.0039062;
const DIV_512: f64 = 0.0019531;
const DIV_1024: f64 = 0.00097656;

pub(super) fn lsp_unquant(quantizer: LspQuantizer, lsp: &mut [f32], bits: &mut SpeexBits) {
    match quantizer {
        LspQuantizer::Narrowband | LspQuantizer::LowBitrate => {
            for (index, value) in lsp.iter_mut().enumerate() {
                *value = (0.25 * index as f64 + 0.25) as f32;
            }
            add(lsp, &CDBK_NB, bits.unpack(6), DIV_256);
            add(&mut lsp[..5], &CDBK_NB_LOW1, bits.unpack(6), DIV_512);
            if quantizer == LspQuantizer::Narrowband {
                add(&mut lsp[..5], &CDBK_NB_LOW2, bits.unpack(6), DIV_1024);
            }
            add(&mut lsp[5..], &CDBK_NB_HIGH1, bits.unpack(6), DIV_512);
            if quantizer == LspQuantizer::Narrowband {
                add(&mut lsp[5..], &CDBK_NB_HIGH2, bits.unpack(6), DIV_1024);
            }
        }
        LspQuantizer::High => {
            for (index, value) in lsp.iter_mut().enumerate() {
                *value = (0.3125 * index as f64 + 0.75) as f32;
            }
            add(lsp, &HIGH_LSP_CDBK, bits.unpack(6), DIV_256);
            add(lsp, &HIGH_LSP_CDBK2, bits.unpack(6), DIV_512);
        }
    }
}

/// LSP de la sous-trame `subframe` sur `subframes`, entre la trame précédente et la courante,
/// espacés d'au moins `margin`.
pub(super) fn lsp_interpolate(old: &[f32], new: &[f32], lsp: &mut [f32], subframe: usize, subframes: usize, margin: f32) {
    let len = lsp.len();
    let factor = (1.0 + subframe as f32) / subframes as f32;
    for i in 0..len {
        lsp[i] = (1.0 - factor) * old[i] + factor * new[i];
    }
    if lsp[0] < margin {
        lsp[0] = margin;
    }
    let top = std::f64::consts::PI - f64::from(margin);
    if f64::from(lsp[len - 1]) > top {
        lsp[len - 1] = top as f32;
    }
    for i in 1..len - 1 {
        if lsp[i] < lsp[i - 1] + margin {
            lsp[i] = lsp[i - 1] + margin;
        }
        if lsp[i] > lsp[i + 1] - margin {
            lsp[i] = 0.5 * (lsp[i] + lsp[i + 1] - margin);
        }
    }
}

/// Coefficients de prédiction `ak` (ordre pair au plus 10) des LSP, par mise en cascade des
/// polynômes du second ordre de P(z) et Q(z).
pub(super) fn lsp_to_lpc(freq: &[f32], ak: &mut [f32]) {
    let order = freq.len();
    let m = order / 2;
    let mut work = [0f32; 22];
    let mut x_freq = [0f32; 10];
    for (x, &frequency) in x_freq.iter_mut().zip(freq) {
        *x = spx_cos(frequency);
    }
    let (mut xin1, mut xin2) = (1f32, 1f32);
    for j in 0..=order {
        for i in 0..m {
            let n = 4 * i;
            let xout1 = xin1 - 2.0 * x_freq[2 * i] * work[n] + work[n + 1];
            let xout2 = xin2 - 2.0 * x_freq[2 * i + 1] * work[n + 2] + work[n + 3];
            work[n + 1] = work[n];
            work[n + 3] = work[n + 2];
            work[n] = xin1;
            work[n + 2] = xin2;
            xin1 = xout1;
            xin2 = xout2;
        }
        let xout1 = xin1 + work[4 * m];
        let xout2 = xin2 - work[4 * m + 1];
        if j > 0 {
            ak[j - 1] = (xout1 + xout2) * 0.5;
        }
        work[4 * m] = xin1;
        work[4 * m + 1] = xin2;
        xin1 = 0.0;
        xin2 = 0.0;
    }
}
