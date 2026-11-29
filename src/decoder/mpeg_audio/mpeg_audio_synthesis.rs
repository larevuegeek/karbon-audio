//! Banc de filtres polyphase de synthèse (ISO/IEC 11172-3 § 2.4.3.2.2, commun aux trois couches).
//!
//! Pour chaque instant, 32 échantillons de sous-bandes deviennent 32 échantillons PCM :
//! 1. matriçage V[i] = Σ cos((16 + i)(2k + 1)π/64) · S[k], i = 0..64, obtenu par une DCT-II
//!    rapide de 32 points (algorithme de Lee) puis repliée par symétrie :
//!    V[0..16] = D[16..32], V[16] = 0, V[i] = −D[48 − i] (17 ≤ i ≤ 47), V[48] = −D[0],
//!    V[i] = −D[i − 48] (49 ≤ i < 64) ;
//! 2. fenêtrage des 16 derniers vecteurs : avec V_a le vecteur d'âge a (0 : le plus récent),
//!    sortie[j] = Σ_a V_a[32 (a mod 2) + j] · D[32 a + j], 16 multiplications-additions par
//!    échantillon (tableau B.3 pour D).
//!
//! Le fenêtrage traite quatre instants à la fois : chaque coefficient de D sert alors quatre
//! fois par chargement, ce qui allège la lecture mémoire, facteur limitant de cette étape.

use super::mpeg_audio_dct32::dct32;
use super::mpeg_audio_synthesis_window::SYNTHESIS_WINDOW;

/// Vecteurs V conservés : 16 utiles et 4 calculés d'avance, arrondis à une puissance de 2.
const RING: usize = 32;

pub(super) struct SynthesisFilter {
    v: Box<[[f32; 64]; RING]>,
    /// Emplacement du prochain vecteur V.
    next: usize,
}

impl SynthesisFilter {
    pub(super) fn new() -> Self {
        Self {
            v: Box::new([[0.0; 64]; RING]),
            next: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        *self.v = [[0.0; 64]; RING];
        self.next = 0;
    }

    /// Matriçage d'un instant vers l'emplacement `next`.
    #[inline(always)]
    fn matrix(&mut self, row: &[f32]) {
        let d = dct32(row.try_into().unwrap());
        let v = &mut self.v[self.next];
        v[..16].copy_from_slice(&d[16..]);
        v[16] = 0.0;
        for i in 17..48 {
            v[i] = -d[48 - i];
        }
        v[48] = -d[0];
        for i in 49..64 {
            v[i] = -d[i - 48];
        }
        self.next = (self.next + 1) % RING;
    }

    /// Fenêtrage de `COUNT` instants consécutifs, le plus ancien à l'emplacement `oldest`.
    #[inline(always)]
    fn window<const COUNT: usize>(&self, oldest: usize, output: &mut [f32]) {
        for chunk in 0..4 {
            let mut sums = [[0f32; 8]; COUNT];
            for age in 0..16 {
                let base = 32 * age + 8 * chunk;
                let coefficients: &[f32; 8] = SYNTHESIS_WINDOW[base..base + 8].try_into().unwrap();
                let half = 32 * (age % 2) + 8 * chunk;
                for (slot, sum) in sums.iter_mut().enumerate() {
                    let index = (oldest + slot + RING - age) % RING;
                    let v: &[f32; 8] = self.v[index][half..half + 8].try_into().unwrap();
                    for j in 0..8 {
                        sum[j] += v[j] * coefficients[j];
                    }
                }
            }
            for (slot, sum) in sums.iter().enumerate() {
                output[32 * slot + 8 * chunk..32 * slot + 8 * chunk + 8].copy_from_slice(sum);
            }
        }
    }

    /// Synthétise `slots` instants : `input[32 * t + sb]` (32 sous-bandes par instant) vers
    /// `output[32 * t + j]`.
    pub(super) fn synthesize(&mut self, input: &[f32], slots: usize, output: &mut [f32]) {
        let input = &input[..32 * slots];
        let output = &mut output[..32 * slots];
        let mut t = 0;
        while t + 4 <= slots {
            let oldest = self.next;
            for row in input[32 * t..32 * (t + 4)].chunks_exact(32) {
                self.matrix(row);
            }
            self.window::<4>(oldest, &mut output[32 * t..32 * (t + 4)]);
            t += 4;
        }
        while t < slots {
            let oldest = self.next;
            self.matrix(&input[32 * t..32 * (t + 1)]);
            self.window::<1>(oldest, &mut output[32 * t..32 * (t + 1)]);
            t += 1;
        }
    }
}

#[cfg(test)]
#[path = "mpeg_audio_synthesis_tests.rs"]
mod tests;
