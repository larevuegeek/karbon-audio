//! Conversion DSD → PCM, première étape : décimation vers 8 × 44,1 kHz (ou 8 × 48 kHz).
//!
//! Le flux 1 bit est filtré par un passe-bas FIR (sinus cardinal fenêtré, coupure ≈ 100 kHz)
//! puis décimé. Comme chaque bit vaut +1 ou −1, la contribution de 8 coefficients pour un octet
//! est précalculée dans une table de 256 valeurs : un échantillon de sortie ne coûte que
//! quelques lectures de table. Le bruit de modulation au-delà de la bande audio est ensuite
//! retiré par le rééchantillonneur, qui ramène le signal à la fréquence voulue.
//! Gain unitaire : modulation pleine (tous les bits à 1) = 1,0 ; une modulation de 50 %
//! (référence 0 dB SACD) donne donc 0,5 (−6 dBFS), sans risque d'écrêtage.

use std::io;

/// Octets de fenêtre par octet de décimation : 16 × D coefficients au total.
const WINDOW_BYTES_PER_STEP: usize = 2;
const CUTOFF_HZ: f64 = 100_000.0;

pub struct DsdToPcm {
    /// Octets DSD consommés par échantillon de sortie (1 pour DSD64, 2 pour DSD128…).
    step: usize,
    /// `tables[k][octet]` : contribution de l'octet en position k de la fenêtre.
    tables: Vec<[f32; 256]>,
    history: Vec<Vec<u8>>,
    output_rate: u32,
}

impl DsdToPcm {
    pub fn new(dsd_rate: u32, channels: usize) -> io::Result<Self> {
        // Fréquence intermédiaire : 352 800 Hz (famille 44,1) ou 384 000 Hz (famille 48).
        let output_rate = if dsd_rate % 352_800 == 0 {
            352_800
        } else if dsd_rate % 384_000 == 0 {
            384_000
        } else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Fréquence DSD non prise en charge"));
        };
        let decimation = (dsd_rate / output_rate) as usize;
        if decimation == 0 || decimation % 8 != 0 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Fréquence DSD non prise en charge"));
        }
        let step = decimation / 8;
        let window_bytes = WINDOW_BYTES_PER_STEP * 8 * step;
        let taps = window_bytes * 8;

        // Passe-bas FIR fenêtré (Blackman), centré sur la fenêtre.
        let cutoff = CUTOFF_HZ / f64::from(dsd_rate);
        let center = (taps - 1) as f64 / 2.0;
        let mut coefficients: Vec<f64> = (0..taps)
            .map(|index| {
                let distance = index as f64 - center;
                let x = 2.0 * std::f64::consts::PI * cutoff * distance;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
                let phase = 2.0 * std::f64::consts::PI * index as f64 / (taps - 1) as f64;
                let window = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
                sinc * window
            })
            .collect();
        let sum: f64 = coefficients.iter().sum();
        for coefficient in &mut coefficients {
            *coefficient /= sum;
        }

        let tables = (0..window_bytes)
            .map(|position| {
                let mut table = [0f32; 256];
                for (byte, value) in table.iter_mut().enumerate() {
                    let mut total = 0.0;
                    for bit in 0..8 {
                        // Octets MSB-first : le bit 7 est l'échantillon le plus ancien.
                        let sign = if byte & (0x80 >> bit) != 0 { 1.0 } else { -1.0 };
                        total += sign * coefficients[position * 8 + bit];
                    }
                    *value = total as f32;
                }
                table
            })
            .collect();

        Ok(Self {
            step,
            tables,
            // Fenêtre initiale : silence DSD (alternance 0x69, moyenne nulle).
            history: vec![vec![0x69; window_bytes - step]; channels],
            output_rate,
        })
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    /// Coefficients du passe-bas (fenêtre de Blackman).
    pub fn filter_taps(&self) -> u32 {
        (self.tables.len() * 8) as u32
    }

    /// Convertit un bloc DSD (octets MSB-first par canal) ; les échantillons PCM sont ajoutés.
    pub fn process(&mut self, input: &[&[u8]], output: &mut [Vec<f32>]) {
        let window = self.tables.len();
        for ((history, plane), target) in self.history.iter_mut().zip(input).zip(output.iter_mut()) {
            history.extend_from_slice(plane);
            let mut start = 0;
            while start + window <= history.len() {
                // Quatre sommes partielles : les additions ne s'attendent plus les unes les autres.
                let bytes = &history[start..start + window];
                let mut partial = [0f32; 4];
                for (index, (table, &byte)) in self.tables.iter().zip(bytes).enumerate() {
                    partial[index & 3] += table[byte as usize];
                }
                target.push((partial[0] + partial[1]) + (partial[2] + partial[3]));
                start += self.step;
            }
            history.drain(..start);
        }
    }
}

#[cfg(test)]
#[path = "dsd_to_pcm_tests.rs"]
mod tests;
