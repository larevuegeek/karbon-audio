//! Bancs de filtres QMF complexes du SBR (ISO/IEC 14496-3, 4.6.18.4) : analyse à 32 bandes,
//! synthèse à 64 bandes et synthèse sous-échantillonnée à 32 bandes.
//!
//! Transformées rapides par intervalle QMF :
//! - analyse : les 64 sommes u(n) se replient en 32 valeurs complexes u(n) + i·u(n + 32) ;
//!   une FFT de 32 points donne les bandes paires, et par conjugaison les bandes impaires ;
//! - synthèse : les 128 valeurs v(n) sont une DCT-IV de Re X et une DCT-IV de Im X renversée
//!   (soit une DST-IV), de 64 points chacune, dépliées par symétrie ;
//! - synthèse sous-échantillonnée (rare) : FFT de 64 points.
//! Les échantillons du cœur AAC sont des flottants normalisés ; le SBR raisonne sur l'échelle
//! entière 16 bits de la norme : l'analyse multiplie par 32768 et la synthèse divise d'autant
//! (énergies d'enveloppe absolues).

use super::aac_fft::{Fft, SplitBuffer};
use super::aac_sbr_tables::QMF_WINDOW;
use std::f64::consts::PI;
use std::sync::OnceLock;

/// Valeur complexe (réel, imaginaire).
pub(crate) type Complex = [f32; 2];

/// Échelle entière de la norme (échantillons 16 bits).
const PCM_SCALE: f64 = 32768.0;
/// Historique de l'analyse : 320 échantillons de fenêtre moins un intervalle.
const ANALYSIS_HISTORY: usize = 288;
/// Plus grande trame du cœur : 32 intervalles de 32 échantillons.
const MAX_CORE_FRAME: usize = 1024;
/// Prises de la fenêtre de synthèse à 64 bandes : (décalage dans v, décalage dans c).
const SYNTHESIS_TAPS: [(usize, usize); 10] =
    [(0, 0), (192, 64), (256, 128), (448, 192), (512, 256), (704, 320), (768, 384), (960, 448), (1024, 512), (1216, 576)];

struct QmfTables {
    /// Fenêtre d'analyse par bloc de 64, renversée : c(2(63 - p + 64j)) × 2 × 32768.
    analysis_window: [[f32; 64]; 5],
    /// e^{-iπn/64}, n < 32 (rotation d'entrée de la FFT directe).
    analysis_pre: [Complex; 32],
    /// e^{-iπ(k+½)/128}, k < 32.
    analysis_post: [Complex; 32],
    /// DCT-IV de 64 points par FFT de 32 : rotation d'entrée (échelle 1 / (64 × 32768)
    /// comprise) et de sortie, e^{-iπ(p + 1/8)/64}.
    dct_pre: [Complex; 32],
    dct_post: [Complex; 32],
    /// e^{iπ(k+½)·127,5/64}, k < 32 : phase qui reproduit la référence de conformité
    /// (al_sbr_sr_48_2_fsaac48), à un demi-échantillon de la forme en 2n - 127.
    down_pre: [Complex; 32],
    /// (cos, sin)(πn/64) / (64 × 32768), n < 64.
    down_post: [Complex; 64],
    /// c(2n) pour la synthèse à 32 bandes.
    window_down: [f32; 320],
    fft32: Fft,
    fft64: Fft,
}

fn rotation(angle: f64) -> Complex {
    [angle.cos() as f32, angle.sin() as f32]
}

fn tables() -> &'static QmfTables {
    static TABLES: OnceLock<QmfTables> = OnceLock::new();
    TABLES.get_or_init(|| QmfTables {
        analysis_window: std::array::from_fn(|j| {
            std::array::from_fn(|p| (f64::from(QMF_WINDOW[2 * (63 - p + 64 * j)]) * 2.0 * PCM_SCALE) as f32)
        }),
        analysis_pre: std::array::from_fn(|n| rotation(-PI * n as f64 / 64.0)),
        analysis_post: std::array::from_fn(|k| rotation(-PI * (k as f64 + 0.5) / 128.0)),
        dct_pre: std::array::from_fn(|p| {
            let [c, s] = rotation(-PI * (p as f64 + 0.125) / 64.0);
            let scale = (1.0 / (64.0 * PCM_SCALE)) as f32;
            [c * scale, s * scale]
        }),
        dct_post: std::array::from_fn(|q| rotation(-PI * (q as f64 + 0.125) / 64.0)),
        down_pre: std::array::from_fn(|k| rotation(PI * (k as f64 + 0.5) * 127.5 / 64.0)),
        down_post: std::array::from_fn(|n| {
            let [c, s] = rotation(PI * n as f64 / 64.0);
            let scale = (1.0 / (64.0 * PCM_SCALE)) as f32;
            [c * scale, s * scale]
        }),
        window_down: std::array::from_fn(|n| QMF_WINDOW[2 * n]),
        fft32: Fft::new(32),
        fft64: Fft::new(64),
    })
}

/// Tampons de travail des transformées, partagés par tous les bancs d'un élément.
pub(crate) struct QmfWork {
    data: SplitBuffer,
    scratch: SplitBuffer,
    /// Seconde transformée de la synthèse (partie imaginaire).
    other: SplitBuffer,
    other_scratch: SplitBuffer,
    /// Sommes u(n) de l'analyse, renversées.
    real: [f32; 64],
}

impl QmfWork {
    pub(crate) fn new() -> Self {
        Self {
            data: SplitBuffer::new(64),
            scratch: SplitBuffer::new(64),
            other: SplitBuffer::new(32),
            other_scratch: SplitBuffer::new(32),
            real: [0.0; 64],
        }
    }
}

/// Banc d'analyse à 32 bandes d'un canal.
pub(crate) struct QmfAnalysis {
    /// Fin de la trame précédente (288 échantillons) suivie de la trame courante.
    buffer: Vec<f32>,
}

impl QmfAnalysis {
    pub(crate) fn new() -> Self {
        Self {
            buffer: vec![0.0; ANALYSIS_HISTORY + MAX_CORE_FRAME],
        }
    }

    pub(crate) fn reset(&mut self) {
        self.buffer.fill(0.0);
    }

    /// Analyse `input` (32 échantillons par intervalle) : `output[l][k]`, k < 32.
    pub(crate) fn analyse(&mut self, input: &[f32], output: &mut [[Complex; 32]], work: &mut QmfWork) {
        let tables = tables();
        let length = input.len().min(MAX_CORE_FRAME) / 32 * 32;
        self.buffer[ANALYSIS_HISTORY..ANALYSIS_HISTORY + length].copy_from_slice(&input[..length]);
        for (slot, row) in output.iter_mut().enumerate().take(length / 32) {
            // u(n) = Σ_j x(n + 64j)·c(2(n + 64j)) avec x(n) = buffer[base + 319 - n] ; rangées
            // renversées (p = 63 - n) pour des accès contigus.
            let base = 32 * slot;
            let reversed = &mut work.real;
            reversed.fill(0.0);
            for (j, window) in tables.analysis_window.iter().enumerate() {
                let samples = &self.buffer[base + 256 - 64 * j..base + 320 - 64 * j];
                for ((sum, &sample), &coefficient) in reversed.iter_mut().zip(samples).zip(window) {
                    *sum += sample * coefficient;
                }
            }
            // conj(h(n)) = (u(n) - i·u(n + 32))·e^{-iπn/64}.
            for n in 0..32 {
                let (a, b) = (reversed[63 - n], reversed[31 - n]);
                let [c, s] = tables.analysis_pre[n];
                work.data.re[n] = a * c + b * s;
                work.data.im[n] = a * s - b * c;
            }
            let (re, im) = tables.fft32.transform(&mut work.data, &mut work.scratch);
            // Bandes paires : H(k/2) = conj(B(k/2)) ; impaires : conj(H(32 - (k+1)/2)) = B(...).
            for (k, value) in row.iter_mut().enumerate() {
                let (b_re, b_im) = if k & 1 == 0 {
                    (re[k / 2], -im[k / 2])
                } else {
                    let index = (32 - (k + 1) / 2) & 31;
                    (re[index], im[index])
                };
                let [c, s] = tables.analysis_post[k];
                *value = [b_re * c - b_im * s, b_re * s + b_im * c];
            }
        }
        self.buffer.copy_within(length..length + ANALYSIS_HISTORY, 0);
    }
}

/// Banc de synthèse d'un canal : 64 bandes, ou 32 en mode sous-échantillonné.
pub(crate) struct QmfSynthesis {
    /// Tampon glissant : la fenêtre v courante est `buffer[offset..offset + 20 × bandes]`.
    buffer: Vec<f32>,
    offset: usize,
    bands: usize,
}

impl QmfSynthesis {
    pub(crate) fn new(bands: usize) -> Self {
        let length = 20 * bands + 2 * bands * 32;
        Self {
            buffer: vec![0.0; length],
            offset: length - 18 * bands,
            bands,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.offset = self.buffer.len() - 18 * self.bands;
    }

    /// Synthétise un intervalle par ligne de `input` ; `bands` échantillons chacun.
    pub(crate) fn synthesize(&mut self, input: &[[Complex; 64]], output: &mut [f32], work: &mut QmfWork) {
        let tables = tables();
        let bands = self.bands;
        let step = 2 * bands;
        let kept = 18 * bands;
        for (row, out) in input.iter().zip(output.chunks_exact_mut(bands)) {
            if self.offset < step {
                let length = self.buffer.len();
                self.buffer.copy_within(self.offset..self.offset + kept, length - kept);
                self.offset = length - kept;
            }
            self.offset -= step;
            let v = &mut self.buffer[self.offset..self.offset + 20 * bands];
            if bands == 64 {
                synthesis_values(row, v, work, tables);
                let (first_v, first_c) = SYNTHESIS_TAPS[0];
                for ((sample, &value), &coefficient) in out.iter_mut().zip(&v[first_v..first_v + 64]).zip(&QMF_WINDOW[first_c..first_c + 64]) {
                    *sample = value * coefficient;
                }
                for &(offset_v, offset_c) in &SYNTHESIS_TAPS[1..] {
                    let values = &v[offset_v..offset_v + 64];
                    let window = &QMF_WINDOW[offset_c..offset_c + 64];
                    for ((sample, &value), &coefficient) in out.iter_mut().zip(values).zip(window) {
                        *sample += value * coefficient;
                    }
                }
            } else {
                for k in 0..32 {
                    let [x_re, x_im] = row[k];
                    let [c, s] = tables.down_pre[k];
                    // conj(X) · e^{iθ}
                    work.data.re[k] = x_re * c + x_im * s;
                    work.data.im[k] = x_re * s - x_im * c;
                }
                work.data.re[32..64].fill(0.0);
                work.data.im[32..64].fill(0.0);
                let (re, im) = tables.fft64.transform(&mut work.data, &mut work.scratch);
                for n in 0..64 {
                    let [c, s] = tables.down_post[n];
                    v[n] = c * re[n] + s * im[n];
                }
                for (k, sample) in out.iter_mut().enumerate() {
                    let mut sum = 0.0;
                    for n in 0..5 {
                        sum += v[128 * n + k] * tables.window_down[64 * n + k];
                        sum += v[128 * n + 96 + k] * tables.window_down[64 * n + 32 + k];
                    }
                    *sample = sum;
                }
            }
        }
    }
}

/// v(n) = Re Σ X(k)·e^{iπ(k+½)(2n-255)/128} / (64 × 32768), n < 128. Avec C la DCT-IV de
/// Re X et S(m) = (-1)^m · D(m), D la DCT-IV de Im X renversé (DST-IV de Im X) :
/// v(n) = S(n) - C(n) pour n < 64, v(n) = C(127 - n) + S(127 - n) au-delà.
/// Chaque DCT-IV de 64 points passe par une FFT de 32 points sur x(2p) + i·x(63 - 2p) ;
/// sortie u(2q) = Re y(q), u(2q + 1) = -Im y(31 - q), y la FFT tournée.
fn synthesis_values(row: &[Complex; 64], v: &mut [f32], work: &mut QmfWork, tables: &QmfTables) {
    for p in 0..32 {
        let [c, s] = tables.dct_pre[p];
        // Re X : x(2p) = Re X(2p), x(63 - 2p) = Re X(63 - 2p).
        let (a, b) = (row[2 * p][0], row[63 - 2 * p][0]);
        work.data.re[p] = a * c - b * s;
        work.data.im[p] = a * s + b * c;
        // Im X renversé : x(2p) = Im X(63 - 2p), x(63 - 2p) = Im X(2p).
        let (a, b) = (row[63 - 2 * p][1], row[2 * p][1]);
        work.other.re[p] = a * c - b * s;
        work.other.im[p] = a * s + b * c;
    }
    let fft = &tables.fft32;
    let (c_re, c_im) = fft.transform(&mut work.data, &mut work.scratch);
    let (d_re, d_im) = fft.transform(&mut work.other, &mut work.other_scratch);
    // Rotation de sortie : (Re, Im) de C puis de D.
    let mut rotated = [[0.0f32; 4]; 32];
    for q in 0..32 {
        let [c, s] = tables.dct_post[q];
        rotated[q] = [
            c_re[q] * c - c_im[q] * s,
            c_re[q] * s + c_im[q] * c,
            d_re[q] * c - d_im[q] * s,
            d_re[q] * s + d_im[q] * c,
        ];
    }
    for q in 0..32 {
        let [cr, _, dr, _] = rotated[q];
        let [_, ci, _, di] = rotated[31 - q];
        // n = 2q : C = cr, S = dr ; n = 2q + 1 : C = -ci, S = di (signe (-1)^n).
        v[2 * q] = dr - cr;
        v[127 - 2 * q] = cr + dr;
        v[2 * q + 1] = di + ci;
        v[126 - 2 * q] = di - ci;
    }
}

#[cfg(test)]
#[path = "aac_qmf_tests.rs"]
mod tests;
