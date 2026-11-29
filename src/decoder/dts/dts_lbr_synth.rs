//! Reconstruction des résidus LBR et banc de synthèse (clauses 9.6.3.4 à 9.6.4) : grille de
//! facteurs haute résolution, bruit des sous-bandes non transmises, mise à l'échelle,
//! stéréo M/S et partielle, prédiction inverse, puis banc hybride (fenêtre courte et MDCT à
//! 8 points par sous-bande), fonctions de base tonales, IMDCT et fenêtre longue.

use super::dts_lbr::{AMP_MAX, LbrDecoder, SUBBANDS, TIME_HISTORY, TIME_SAMPLES, ts_base};
use super::dts_lbr_tables::{
    BANK_COEFF, GRID_1_WEIGHTS, QUANT_AMP, SCF_TO_GRID_1, SCF_TO_GRID_2, ST_COEFF,
};

/// Prédiction inverse de `count` échantillons à partir de `start` (huit précédents lus).
fn predict(samples: &mut [f32], start: usize, coeff: &[f32; 8], count: usize) {
    for i in start..start + count {
        let mut prediction = 0.0;
        for (j, &c) in coeff.iter().enumerate() {
            prediction += c * samples[i - j - 1];
        }
        samples[i] -= prediction;
    }
}

impl LbrDecoder {
    /// Facteurs haute résolution : grille 1 interpolée, moins la grille 3 (sous-bandes 4 et
    /// suivantes).
    pub(super) fn decode_grid(&mut self, ch1: usize, ch2: usize) {
        for ch in ch1..=ch2 {
            for sb in 0..self.nsubbands {
                let g1 = usize::from(SCF_TO_GRID_1[sb]);
                let (a, b) = (self.grid_1_scf[ch][g1], self.grid_1_scf[ch][g1 + 1]);
                let (w1, w2) = (
                    i32::from(GRID_1_WEIGHTS[g1][sb]),
                    i32::from(GRID_1_WEIGHTS[g1 + 1][sb]),
                );
                for i in 0..8 {
                    let scf = (w1 * i32::from(a[i]) + w2 * i32::from(b[i])) >> 7;
                    self.high_res_scf[ch][sb][i] = if sb < 4 {
                        scf as u8
                    } else {
                        (scf - i32::from(self.grid_3_avg[ch][sb - 4])
                            - i32::from(self.grid_3_scf[ch][sb - 4][i]))
                            as u8
                    };
                }
            }
        }
    }

    /// Sous-bandes non transmises : silence pour les deux premières, bruit ensuite, modulé
    /// au-delà de la dixième par l'enveloppe des sous-bandes 2 à 5.
    pub(super) fn random_ts(&mut self, ch1: usize, ch2: usize) {
        for ch in ch1..=ch2 {
            for sb in 0..self.nsubbands {
                if self.ch_pres[ch] & (1 << sb) != 0 {
                    continue;
                }
                let base = ts_base(ch, sb);
                if sb < 2 {
                    self.time_samples[base..base + TIME_SAMPLES].fill(0.0);
                } else if sb < 10 {
                    for i in 0..TIME_SAMPLES {
                        self.time_samples[base + i] = self.lbr_rand(sb);
                    }
                } else {
                    for block in 0..TIME_SAMPLES / 8 {
                        let mut accum = [0.0f32; 8];
                        for k in 2..6 {
                            let other = ts_base(ch, k) + block * 8;
                            for (j, value) in accum.iter_mut().enumerate() {
                                *value += self.time_samples[other + j].abs();
                            }
                        }
                        for (j, &value) in accum.iter().enumerate() {
                            let noise = self.lbr_rand(sb);
                            self.time_samples[base + block * 8 + j] = (value * 0.25 + 0.5) * noise;
                        }
                    }
                }
            }
        }
    }

    fn synth_lpc(&mut self, ch1: usize, ch2: usize, sb: usize) {
        let f = (self.framenum & 1) as usize;
        for ch in ch1..=ch2 {
            if self.ch_pres[ch] & (1 << sb) == 0 {
                continue;
            }
            let base = ts_base(ch, sb);
            let (previous, current) = (self.lpc_coeff[f ^ 1][ch][sb], self.lpc_coeff[f][ch][sb]);
            let samples = &mut self.time_samples;
            if sb < 2 {
                predict(samples, base, &previous[1], 16);
                predict(samples, base + 16, &current[0], 64);
                predict(samples, base + 80, &current[1], 48);
            } else {
                predict(samples, base, &previous[0], 16);
                predict(samples, base + 16, &current[0], 112);
            }
        }
    }

    /// Mise à l'échelle, stéréo M/S (ou recopie mono) et prédiction inverse.
    pub(super) fn filter_ts(&mut self, ch1: usize, ch2: usize) {
        let amplitude = |scf: u32| QUANT_AMP[scf.min(AMP_MAX) as usize];
        for sb in 0..self.nsubbands {
            for ch in ch1..=ch2 {
                let base = ts_base(ch, sb);
                let hr_scf = self.high_res_scf[ch][sb];
                let samples = &mut self.time_samples[base..base + TIME_SAMPLES];
                if sb < 4 {
                    for (block, chunk) in samples.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                        let scale = amplitude(u32::from(hr_scf[block]));
                        for value in chunk {
                            *value *= scale;
                        }
                    }
                } else {
                    let g2_scf = &self.grid_2_scf[ch][usize::from(SCF_TO_GRID_2[sb])];
                    for (i, pair) in samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        let scf = (i32::from(hr_scf[i / 8]) - i32::from(g2_scf[i])) as u32;
                        let scale = amplitude(scf);
                        pair[0] *= scale;
                        pair[1] *= scale;
                    }
                }
            }
            if ch1 != ch2 {
                self.stereo(ch1, ch2, sb);
            }
            if sb < 3 {
                self.synth_lpc(ch1, ch2, sb);
            }
        }
    }

    fn stereo(&mut self, ch1: usize, ch2: usize, sb: usize) {
        let left_base = ts_base(ch1, sb);
        let right_base = ts_base(ch2, sb);
        let ch2_pres = self.ch_pres[ch2] & (1 << sb) != 0;
        let part_stereo = self.part_stereo_pres & (1 << ch1) != 0;
        for i in 0..TIME_SAMPLES / 16 {
            let sbms = (self.sec_ch_sbms[ch1 / 2][sb] >> i) & 1 != 0;
            let lrms = (self.sec_ch_lrms[ch1 / 2][sb] >> i) & 1 != 0;
            for j in 0..16 {
                let (l, r) = (left_base + i * 16 + j, right_base + i * 16 + j);
                let (left, right) = (self.time_samples[l], self.time_samples[r]);
                let (left, right) = if sb >= self.min_mono_subband {
                    if lrms && ch2_pres {
                        (right, if sbms { -left } else { left })
                    } else if !ch2_pres {
                        (left, if sbms && part_stereo { -left } else { left })
                    } else {
                        (left, right)
                    }
                } else if sbms && ch2_pres {
                    ((left + right) * 0.5, (left - right) * 0.5)
                } else {
                    (left, right)
                };
                self.time_samples[l] = left;
                self.time_samples[r] = right;
            }
        }
    }

    /// Stéréo partielle : sous-bandes mono du second canal modulées par les coefficients
    /// interpolés sur quatre quarts de trame.
    pub(super) fn decode_part_stereo(&mut self, ch1: usize, ch2: usize) {
        for ch in ch1..=ch2 {
            for sb in self.min_mono_subband..self.nsubbands {
                if self.ch_pres[ch2] & (1 << sb) != 0 {
                    continue;
                }
                let coefficients = self.part_stereo[ch][(sb - self.min_mono_subband) / 4];
                let base = ts_base(ch, sb);
                for sf in 1..=4 {
                    let prev = ST_COEFF[usize::from(coefficients[sf - 1])];
                    let next = ST_COEFF[usize::from(coefficients[sf])];
                    let start = base + (sf - 1) * 32;
                    for (i, value) in self.time_samples[start..start + 32].iter_mut().enumerate() {
                        *value *= (32 - i) as f32 * prev + i as f32 * next;
                    }
                }
            }
        }
    }

    /// Banc hybride : fenêtre courte et MDCT à 8 points de quatre échantillons de chaque
    /// sous-bande, puis annulation du repliement entre sous-bandes hautes.
    fn hybrid_bank(&self, output: &mut [f32; SUBBANDS * 4], ch: usize, offset: usize) {
        let [sw0, sw1, sw2, sw3, c1, c2, c3, c4, al1, al2] = BANK_COEFF;
        let len = self.nsubbands;
        for i in 0..len {
            let src = &self.time_samples[ts_base(ch, i) + offset - 4..ts_base(ch, i) + offset + 4];
            let a = src[0] * sw0 - src[3] * sw3;
            let b = src[1] * sw1 - src[2] * sw2;
            let c = src[6] * sw1 + src[5] * sw2;
            let d = src[7] * sw0 + src[4] * sw3;
            output[i * 4] = c1 * b - c2 * c + c4 * a - c3 * d;
            output[i * 4 + 1] = c1 * d - c2 * a - c4 * b - c3 * c;
            output[i * 4 + 2] = c3 * b + c2 * d - c4 * c + c1 * a;
            output[i * 4 + 3] = c3 * a - c2 * b + c4 * d - c1 * c;
        }
        for i in 12..len.saturating_sub(1) {
            let a = output[i * 4 + 3] * al1;
            let b = output[i * 4 + 4] * al1;
            output[i * 4 + 3] += b - a;
            output[i * 4 + 4] -= b + a;
            let a = output[i * 4 + 2] * al2;
            let b = output[i * 4 + 5] * al2;
            output[i * 4 + 2] += b - a;
            output[i * 4 + 5] -= b + a;
        }
    }

    /// Synthèse d'un canal : 32 sous-trames de `len` échantillons dans `output`.
    pub(super) fn transform_channel(&mut self, ch: usize, output: &mut [f32]) {
        let Some(mut imdct) = self.imdct.take() else {
            return;
        };
        let len = imdct.size();
        let mut values = [0.0f32; SUBBANDS * 4];
        let mut result = [0.0f32; SUBBANDS * 8];
        for sf in 0..TIME_SAMPLES / 4 {
            self.hybrid_bank(&mut values, ch, sf * 4);
            self.base_func_synth(ch, &mut values, sf as i32);
            imdct.inverse(&values[..len], &mut result[..2 * len]);
            let block = &mut output[sf * len..(sf + 1) * len];
            let history = &mut self.history[ch];
            for i in 0..len {
                block[i] = result[i] * self.window[i] + history[i];
            }
            for i in 0..len {
                history[i] = result[len + i] * self.window[len - 1 - i];
            }
        }
        self.imdct = Some(imdct);
        // Historique de la prédiction et du banc hybride.
        for sb in 0..self.nsubbands {
            let base = ts_base(ch, sb) - TIME_HISTORY;
            self.time_samples.copy_within(
                base + TIME_SAMPLES..base + TIME_SAMPLES + TIME_HISTORY,
                base,
            );
        }
    }
}
