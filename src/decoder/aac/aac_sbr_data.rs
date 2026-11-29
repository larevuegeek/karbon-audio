//! Lecture des données SBR (ISO/IEC 14496-3, 4.4.2.8, sémantique 4.5.2.8) : en-tête, grille
//! temporelle, sens du codage différentiel, filtrage inverse, enveloppes, planchers de bruit et
//! sinusoïdes ajoutées. Valeurs quantifiées seulement : la déquantification a lieu au rendu.

use super::aac_sbr_freq::{FrequencyTables, SpectrumParams};
use super::aac_sbr_tables::{
    HUFF_ENV_1_5DB_F, HUFF_ENV_1_5DB_T, HUFF_ENV_3_0DB_F, HUFF_ENV_3_0DB_T, HUFF_ENV_BAL_1_5DB_F,
    HUFF_ENV_BAL_1_5DB_T, HUFF_ENV_BAL_3_0DB_F, HUFF_ENV_BAL_3_0DB_T, HUFF_NOISE_3_0DB_T,
    HUFF_NOISE_BAL_3_0DB_T,
};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

pub(crate) const FIXFIX: u8 = 0;
pub(crate) const FIXVAR: u8 = 1;
pub(crate) const VARFIX: u8 = 2;
/// Enveloppes par trame au plus (VARVAR).
pub(crate) const MAX_ENVELOPES: usize = 5;
/// Bandes SBR au plus (64 - 16).
pub(crate) const MAX_BANDS: usize = 48;

/// Paramètres de l'en-tête SBR courant.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SbrHeader {
    pub amp_res: bool,
    pub spectrum: SpectrumParams,
    pub limiter_bands: u8,
    pub limiter_gains: u8,
    pub interpol_freq: bool,
    pub smoothing_mode: bool,
}

impl Default for SbrHeader {
    fn default() -> Self {
        Self {
            amp_res: false,
            spectrum: SpectrumParams::UNSET,
            limiter_bands: 0,
            limiter_gains: 0,
            interpol_freq: false,
            smoothing_mode: false,
        }
    }
}

/// Lit sbr_header() ; rend (spectre modifié, bandes du limiteur modifiées).
pub(crate) fn read_header(reader: &mut BitReader<'_>, header: &mut SbrHeader) -> io::Result<(bool, bool)> {
    let previous = *header;
    header.amp_res = reader.read_bit()?;
    let start_freq = reader.read_bits(4)? as u8;
    let stop_freq = reader.read_bits(4)? as u8;
    let xover_band = reader.read_bits(3)? as u8;
    reader.read_bits(2)?; // bs_reserved
    let extra_1 = reader.read_bit()?;
    let extra_2 = reader.read_bit()?;
    let (freq_scale, alter_scale, noise_bands) = if extra_1 {
        (reader.read_bits(2)? as u8, reader.read_bits(1)? as u8, reader.read_bits(2)? as u8)
    } else {
        (2, 1, 2)
    };
    header.spectrum = SpectrumParams {
        start_freq,
        stop_freq,
        xover_band,
        freq_scale,
        alter_scale,
        noise_bands,
    };
    if extra_2 {
        header.limiter_bands = reader.read_bits(2)? as u8;
        header.limiter_gains = reader.read_bits(2)? as u8;
        header.interpol_freq = reader.read_bit()?;
        header.smoothing_mode = reader.read_bit()?;
    } else {
        header.limiter_bands = 2;
        header.limiter_gains = 2;
        header.interpol_freq = true;
        header.smoothing_mode = true;
    }
    Ok((
        header.spectrum != previous.spectrum,
        header.limiter_bands != previous.limiter_bands,
    ))
}

/// Données SBR d'un canal : trame courante et ce qu'il faut garder de la précédente.
#[derive(Clone)]
pub(crate) struct SbrChannelData {
    pub frame_class: u8,
    pub num_env: usize,
    pub num_noise: usize,
    /// Résolution d'amplitude effective (3 dB si vrai).
    pub amp_res: bool,
    /// Résolution fréquentielle des enveloppes : [0] dernière de la trame précédente.
    pub freq_res: [u8; MAX_ENVELOPES + 1],
    /// Bornes des enveloppes, en intervalles de 2 bandes QMF.
    pub t_env: [u8; MAX_ENVELOPES + 1],
    /// Dernière borne de la trame précédente.
    pub t_env_old_end: u8,
    pub t_q: [u8; 3],
    /// Enveloppes transitoires : l_A de la trame précédente rapporté à celle-ci, puis l_A.
    pub e_a: [i32; 2],
    pub df_env: [bool; MAX_ENVELOPES],
    pub df_noise: [bool; 2],
    /// Modes de filtrage inverse : [0] courants, [1] précédents.
    pub invf: [[u8; 5]; 2],
    /// Enveloppes quantifiées : [0] dernière de la trame précédente.
    pub env_q: [[i32; MAX_BANDS]; MAX_ENVELOPES + 1],
    pub noise_q: [[i32; 5]; 3],
    pub add_harmonic_flag: bool,
    pub add_harmonic: [bool; MAX_BANDS],
}

impl Default for SbrChannelData {
    fn default() -> Self {
        Self {
            frame_class: FIXFIX,
            num_env: 0,
            num_noise: 0,
            amp_res: false,
            freq_res: [0; MAX_ENVELOPES + 1],
            t_env: [0; MAX_ENVELOPES + 1],
            t_env_old_end: 0,
            t_q: [0; 3],
            e_a: [0, -1],
            df_env: [false; MAX_ENVELOPES],
            df_noise: [false; 2],
            invf: [[0; 5]; 2],
            env_q: [[0; MAX_BANDS]; MAX_ENVELOPES + 1],
            noise_q: [[0; 5]; 3],
            add_harmonic_flag: false,
            add_harmonic: [false; MAX_BANDS],
        }
    }
}

/// ceil(log2(n + 1)) : bits de bs_pointer pour n enveloppes.
const POINTER_BITS: [u32; MAX_ENVELOPES + 1] = [0, 1, 2, 2, 3, 3];

fn grid_error() -> io::Error {
    invalid_data("Grille temporelle SBR invalide")
}

impl SbrChannelData {
    /// sbr_grid() : bornes des enveloppes et des planchers de bruit (4.6.18.3.3).
    pub(crate) fn read_grid(&mut self, reader: &mut BitReader<'_>, header_amp_res: bool, slots: u8) -> io::Result<()> {
        let old_num_env = self.num_env;
        self.freq_res[0] = self.freq_res[old_num_env];
        self.amp_res = header_amp_res;
        self.t_env_old_end = self.t_env[old_num_env];
        let mut trail = i32::from(slots);
        let mut pointer = 0usize;
        let class = reader.read_bits(2)? as u8;
        let mut borders = [0i32; MAX_ENVELOPES + 1];
        let num_env;
        match class {
            FIXFIX => {
                num_env = 1usize << reader.read_bits(2)?;
                if num_env > MAX_ENVELOPES {
                    return Err(grid_error());
                }
                if num_env == 1 {
                    self.amp_res = false;
                }
                borders[num_env] = trail;
                let step = (trail + (num_env as i32 >> 1)) / num_env as i32;
                for i in 0..num_env - 1 {
                    borders[i + 1] = borders[i] + step;
                }
                let resolution = reader.read_bits(1)? as u8;
                self.freq_res[1..=num_env].fill(resolution);
            }
            FIXVAR => {
                trail += reader.read_bits(2)? as i32;
                let relative = reader.read_bits(2)? as usize;
                num_env = relative + 1;
                borders[num_env] = trail;
                for i in (1..=relative).rev() {
                    borders[i] = borders[i + 1] - 2 * reader.read_bits(2)? as i32 - 2;
                }
                pointer = reader.read_bits(POINTER_BITS[num_env])? as usize;
                for i in 0..num_env {
                    self.freq_res[num_env - i] = reader.read_bits(1)? as u8;
                }
            }
            VARFIX => {
                borders[0] = reader.read_bits(2)? as i32;
                let relative = reader.read_bits(2)? as usize;
                num_env = relative + 1;
                borders[num_env] = trail;
                for i in 0..relative {
                    borders[i + 1] = borders[i] + 2 * reader.read_bits(2)? as i32 + 2;
                }
                pointer = reader.read_bits(POINTER_BITS[num_env])? as usize;
                for i in 1..=num_env {
                    self.freq_res[i] = reader.read_bits(1)? as u8;
                }
            }
            // VARVAR
            _ => {
                borders[0] = reader.read_bits(2)? as i32;
                trail += reader.read_bits(2)? as i32;
                let lead = reader.read_bits(2)? as usize;
                let tail = reader.read_bits(2)? as usize;
                num_env = lead + tail + 1;
                if num_env > MAX_ENVELOPES {
                    return Err(grid_error());
                }
                borders[num_env] = trail;
                for i in 0..lead {
                    borders[i + 1] = borders[i] + 2 * reader.read_bits(2)? as i32 + 2;
                }
                for i in (num_env - tail..num_env).rev() {
                    borders[i] = borders[i + 1] - 2 * reader.read_bits(2)? as i32 - 2;
                }
                pointer = reader.read_bits(POINTER_BITS[num_env])? as usize;
                for i in 1..=num_env {
                    self.freq_res[i] = reader.read_bits(1)? as u8;
                }
            }
        }
        self.num_env = num_env;
        self.frame_class = class;
        for (target, &border) in self.t_env.iter_mut().zip(&borders[..=num_env]) {
            *target = border.clamp(0, 255) as u8;
        }
        if pointer > num_env + 1 || borders[..=num_env].windows(2).any(|pair| pair[0] >= pair[1] || pair[0] < 0) {
            return Err(grid_error());
        }
        self.num_noise = if num_env > 1 { 2 } else { 1 };
        self.t_q[0] = self.t_env[0];
        self.t_q[self.num_noise] = self.t_env[num_env];
        if self.num_noise > 1 {
            let index = if class == FIXFIX {
                num_env >> 1
            } else if class & 1 != 0 {
                num_env - (pointer.max(2) - 1)
            } else {
                match pointer {
                    0 => 1,
                    1 => num_env - 1,
                    _ => pointer - 1,
                }
            };
            self.t_q[1] = self.t_env[index];
        }
        self.e_a[0] = if self.e_a[1] == old_num_env as i32 { 0 } else { -1 };
        self.e_a[1] = -1;
        if class & 1 != 0 && pointer != 0 {
            self.e_a[1] = (num_env + 1 - pointer) as i32;
        } else if class == VARFIX && pointer > 1 {
            self.e_a[1] = pointer as i32 - 1;
        }
        Ok(())
    }

    /// Grille partagée d'un canal couplé : copie de celle du premier canal.
    pub(crate) fn copy_grid(&mut self, source: &Self) {
        self.freq_res[0] = self.freq_res[self.num_env];
        self.t_env_old_end = self.t_env[self.num_env];
        self.e_a[0] = if self.e_a[1] == self.num_env as i32 { 0 } else { -1 };
        self.freq_res[1..].copy_from_slice(&source.freq_res[1..]);
        self.t_env = source.t_env;
        self.t_q = source.t_q;
        self.num_env = source.num_env;
        self.amp_res = source.amp_res;
        self.num_noise = source.num_noise;
        self.frame_class = source.frame_class;
        self.e_a[1] = source.e_a[1];
    }

    pub(crate) fn read_dtdf(&mut self, reader: &mut BitReader<'_>) -> io::Result<()> {
        for flag in &mut self.df_env[..self.num_env] {
            *flag = reader.read_bit()?;
        }
        for flag in &mut self.df_noise[..self.num_noise] {
            *flag = reader.read_bit()?;
        }
        Ok(())
    }

    pub(crate) fn read_invf(&mut self, reader: &mut BitReader<'_>, n_q: usize) -> io::Result<()> {
        self.invf[1] = self.invf[0];
        for mode in &mut self.invf[0][..n_q] {
            *mode = reader.read_bits(2)? as u8;
        }
        Ok(())
    }

    /// sbr_envelope() : facteurs d'échelle d'enveloppe, codés en fréquence ou en temps.
    /// `balance` : second canal d'une paire couplée (écarts gauche/droite, pas double).
    pub(crate) fn read_envelope(&mut self, reader: &mut BitReader<'_>, tables: &FrequencyTables, balance: bool) -> io::Result<()> {
        let delta = if balance { 2 } else { 1 };
        let odd = tables.n[1] & 1;
        let (bits, time, frequency): (u32, &[[i8; 2]], &[[i8; 2]]) = match (balance, self.amp_res) {
            (true, true) => (5, &HUFF_ENV_BAL_3_0DB_T, &HUFF_ENV_BAL_3_0DB_F),
            (true, false) => (6, &HUFF_ENV_BAL_1_5DB_T, &HUFF_ENV_BAL_1_5DB_F),
            (false, true) => (6, &HUFF_ENV_3_0DB_T, &HUFF_ENV_3_0DB_F),
            (false, false) => (7, &HUFF_ENV_1_5DB_T, &HUFF_ENV_1_5DB_F),
        };
        let invalid = || invalid_data("Enveloppe SBR hors limites");
        for env in 0..self.num_env {
            let resolution = usize::from(self.freq_res[env + 1]);
            let count = tables.n[resolution];
            if self.df_env[env] {
                let same = self.freq_res[env + 1] == self.freq_res[env];
                for j in 0..count {
                    let k = if same {
                        j
                    } else if resolution == 1 {
                        (j + odd) >> 1
                    } else if j == 0 {
                        0
                    } else {
                        2 * j - odd
                    };
                    let value = self.env_q[env][k] + delta * huffman(reader, time)?;
                    if !(0..=127).contains(&value) {
                        return Err(invalid());
                    }
                    self.env_q[env + 1][j] = value;
                }
            } else {
                self.env_q[env + 1][0] = delta * reader.read_bits(bits)? as i32;
                for j in 1..count {
                    let value = self.env_q[env + 1][j - 1] + delta * huffman(reader, frequency)?;
                    if !(0..=127).contains(&value) {
                        return Err(invalid());
                    }
                    self.env_q[env + 1][j] = value;
                }
            }
        }
        self.env_q[0] = self.env_q[self.num_env];
        Ok(())
    }

    /// sbr_noise() : facteurs des planchers de bruit.
    pub(crate) fn read_noise(&mut self, reader: &mut BitReader<'_>, tables: &FrequencyTables, balance: bool) -> io::Result<()> {
        let delta = if balance { 2 } else { 1 };
        let (time, frequency): (&[[i8; 2]], &[[i8; 2]]) = if balance {
            (&HUFF_NOISE_BAL_3_0DB_T, &HUFF_ENV_BAL_3_0DB_F)
        } else {
            (&HUFF_NOISE_3_0DB_T, &HUFF_ENV_3_0DB_F)
        };
        let invalid = || invalid_data("Plancher de bruit SBR hors limites");
        for noise in 0..self.num_noise {
            if self.df_noise[noise] {
                for j in 0..tables.n_q {
                    let value = self.noise_q[noise][j] + delta * huffman(reader, time)?;
                    if !(0..=30).contains(&value) {
                        return Err(invalid());
                    }
                    self.noise_q[noise + 1][j] = value;
                }
            } else {
                self.noise_q[noise + 1][0] = delta * reader.read_bits(5)? as i32;
                for j in 1..tables.n_q {
                    let value = self.noise_q[noise + 1][j - 1] + delta * huffman(reader, frequency)?;
                    if !(0..=30).contains(&value) {
                        return Err(invalid());
                    }
                    self.noise_q[noise + 1][j] = value;
                }
            }
        }
        self.noise_q[0] = self.noise_q[self.num_noise];
        Ok(())
    }

    /// sbr_sinusoidal_coding() : une sinusoïde possible par bande de haute résolution.
    pub(crate) fn read_sinusoids(&mut self, reader: &mut BitReader<'_>, tables: &FrequencyTables) -> io::Result<()> {
        for flag in &mut self.add_harmonic[..tables.n[1]] {
            *flag = reader.read_bit()?;
        }
        Ok(())
    }
}

/// Décode un symbole d'un arbre au format des tables (feuille négative : valeur + 64).
pub(crate) fn huffman(reader: &mut BitReader<'_>, tree: &[[i8; 2]]) -> io::Result<i32> {
    let mut node = 0usize;
    for _ in 0..32 {
        let pair = tree.get(node).ok_or_else(|| invalid_data("Code de Huffman SBR invalide"))?;
        let entry = pair[usize::from(reader.read_bit()?)];
        if entry < 0 {
            return Ok(i32::from(entry) + 64);
        }
        node = entry as usize;
    }
    Err(invalid_data("Code de Huffman SBR invalide"))
}

#[cfg(test)]
#[path = "aac_sbr_data_tests.rs"]
mod tests;
