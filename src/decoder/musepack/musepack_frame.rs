//! Lecture d'une trame Musepack (1 152 échantillons par canal, 32 sous-bandes de 36
//! échantillons) : résolution de chaque sous-bande, ordre et valeurs des facteurs d'échelle,
//! drapeaux milieu/côté, puis échantillons quantifiés. Portage de libmpcdec (BSD, voir
//! `musepack_tables.rs`). L'état (facteurs d'échelle, sous-bandes de la trame précédente en
//! SV8) passe d'une trame à l'autre.

use super::musepack_huffman::tables;
use super::musepack_tables::{DC, RES_BITS};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

pub(super) const BANDS: usize = 32;
pub(super) const BAND_SAMPLES: usize = 36;

/// Facteur d'échelle « inconnu » après un déplacement SV7 (comme libmpcdec : octets à 1) ;
/// les écarts qui s'y ajoutent dépassent 1024 et rendent la sous-bande quasi muette.
const UNKNOWN_SCF: i32 = 0x0101_0101;

/// Coefficients binomiaux C(n, k), n ≤ 32, k ≤ 16 : codage des combinaisons (SV8).
const fn binomials() -> [[u32; 33]; 17] {
    let mut table = [[0u32; 33]; 17];
    let mut n = 0;
    while n <= 32 {
        table[0][n] = 1;
        let mut k = 1;
        while k <= 16 && k <= n {
            table[k][n] = if k == n { 1 } else { table[k - 1][n - 1] + table[k][n - 1] };
            k += 1;
        }
        n += 1;
    }
    table
}

static BINOMIALS: [[u32; 33]; 17] = binomials();

/// Valeur dans `0..=max` en code tronqué (`max + 1` possibilités).
fn read_bounded(reader: &mut BitReader, max: u32) -> io::Result<u32> {
    if max == 0 {
        return Ok(0);
    }
    let count = max + 1;
    let bits = 32 - (count - 1).leading_zeros();
    let lost = (1u32 << bits) - count;
    let mut value = if bits > 1 { reader.read_bits(bits - 1)? } else { 0 };
    if value >= lost {
        value = ((value << 1) | reader.read_bits(1)?) - lost;
    }
    Ok(value)
}

/// libmpcdec `mpc_bits_log_dec` : valeur dans `0..=max`.
fn read_log(reader: &mut BitReader, max: u32) -> io::Result<u32> {
    if max == 0 {
        return Ok(0);
    }
    // Code sur `bits` bits, ou `bits − 1` pour les plus petites valeurs.
    let bits = 32 - max.leading_zeros();
    let lost = (1u32 << bits) - max - 1;
    let mut value = if bits > 1 { reader.read_bits(bits - 1)? } else { 0 };
    if value >= lost {
        value = ((value << 1) | reader.read_bits(1)?) - lost;
    }
    Ok(value)
}

/// Combinaison de `k` bits à 1 parmi `n` (rang codé), rendue en masque.
fn read_combination(reader: &mut BitReader, mut k: usize, mut n: usize) -> io::Result<u32> {
    if k == 0 || k > 16 || n > 32 || k > n {
        return Err(invalid_data("Combinaison Musepack invalide"));
    }
    let mut code = read_bounded(reader, BINOMIALS[k][n] - 1)?;
    let mut bits = 0u32;
    loop {
        n -= 1;
        if code >= BINOMIALS[k][n] {
            bits |= 1 << n;
            code -= BINOMIALS[k][n];
            k -= 1;
            if k == 0 {
                return Ok(bits);
            }
        }
        if n == 0 {
            return Err(invalid_data("Combinaison Musepack invalide"));
        }
    }
}

pub(super) struct FrameState {
    sv8: bool,
    /// SV7 : plus haute sous-bande ; SV8 : nombre de sous-bandes.
    max_band: usize,
    mid_side: bool,
    pub res: [[i32; BANDS]; 2],
    scfi: [[u32; BANDS]; 2],
    pub scf: [[[i32; 3]; BANDS]; 2],
    dscf_flag: [[bool; BANDS]; 2],
    pub ms_flag: [bool; BANDS],
    pub q: [[[i16; BAND_SAMPLES]; BANDS]; 2],
    last_max_band: usize,
    random: (u32, u32),
}

impl FrameState {
    pub(super) fn new(sv8: bool, max_band: usize, mid_side: bool) -> Self {
        Self {
            sv8,
            max_band,
            mid_side,
            res: [[0; BANDS]; 2],
            scfi: [[0; BANDS]; 2],
            scf: [[[0; 3]; BANDS]; 2],
            dscf_flag: [[false; BANDS]; 2],
            ms_flag: [false; BANDS],
            q: [[[0; BAND_SAMPLES]; BANDS]; 2],
            last_max_band: 0,
            random: (1, 1),
        }
    }

    /// Plus haute sous-bande à requantifier.
    pub(super) fn last_band(&self) -> usize {
        self.max_band.min(BANDS - 1)
    }

    /// Après un déplacement SV7 : facteurs d'échelle inconnus (ou nuls en début de flux).
    pub(super) fn reset_scale_factors(&mut self, unknown: bool) {
        let value = if unknown { UNKNOWN_SCF } else { 0 };
        self.scf = [[[value; 3]; BANDS]; 2];
    }

    /// Générateur de bruit de libmpcdec : deux registres à rétroaction de périodes premières.
    fn random(&mut self) -> u32 {
        let (r1, r2) = self.random;
        let t1 = ((r1 & 0xF5).count_ones() & 1) << 31;
        let t2 = ((r2 >> 25) & 0x63).count_ones() & 1;
        self.random = ((r1 >> 1) | t1, (r2 << 1) | t2);
        self.random.0 ^ self.random.1
    }

    /// Bruit de substitution (résolution −1) : somme de quatre octets aléatoires centrée.
    fn noise(&mut self, q: &mut [i16; BAND_SAMPLES]) {
        for sample in q.iter_mut() {
            let value = self.random();
            *sample = ((value >> 24) + ((value >> 16) & 0xFF) + ((value >> 8) & 0xFF) + (value & 0xFF)) as i16 - 510;
        }
    }

    pub(super) fn read(&mut self, reader: &mut BitReader, key_frame: bool) -> io::Result<()> {
        if self.sv8 { self.read_sv8(reader, key_frame) } else { self.read_sv7(reader) }
    }

    fn read_sv7(&mut self, reader: &mut BitReader) -> io::Result<()> {
        const IDX30: [i16; 27] = [-1, 0, 1, -1, 0, 1, -1, 0, 1, -1, 0, 1, -1, 0, 1, -1, 0, 1, -1, 0, 1, -1, 0, 1, -1, 0, 1];
        const IDX31: [i16; 27] = [-1, -1, -1, 0, 0, 0, 1, 1, 1, -1, -1, -1, 0, 0, 0, 1, 1, 1, -1, -1, -1, 0, 0, 0, 1, 1, 1];
        const IDX32: [i16; 27] = [-1, -1, -1, -1, -1, -1, -1, -1, -1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1];
        const IDX50: [i16; 25] = [-2, -1, 0, 1, 2, -2, -1, 0, 1, 2, -2, -1, 0, 1, 2, -2, -1, 0, 1, 2, -2, -1, 0, 1, 2];
        const IDX51: [i16; 25] = [-2, -2, -2, -2, -2, -1, -1, -1, -1, -1, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2];
        let tables = tables();
        let invalid = || invalid_data("Trame Musepack SV7 invalide");

        // Résolutions : absolues pour la première sous-bande, puis écarts (4 : valeur absolue).
        let mut used = 0;
        for band in 0..=self.max_band {
            for res in &mut self.res {
                res[band] = if band == 0 {
                    reader.read_bits(4)? as i32
                } else {
                    match tables.sv7_header.decode(reader)? {
                        4 => reader.read_bits(4)? as i32,
                        delta => res[band - 1] + delta,
                    }
                };
                if !(-1..=17).contains(&res[band]) {
                    return Err(invalid());
                }
            }
            if self.res[0][band] != 0 || self.res[1][band] != 0 {
                if self.mid_side {
                    self.ms_flag[band] = reader.read_bit()?;
                }
                used = band + 1;
            }
        }

        // Ordre de transmission des facteurs d'échelle.
        for band in 0..used {
            for channel in 0..2 {
                if self.res[channel][band] != 0 {
                    self.scfi[channel][band] = tables.sv7_scfi.decode(reader)? as u32;
                }
            }
        }

        // Facteurs d'échelle : écarts au précédent (8 : valeur absolue sur 6 bits).
        let read_scf = |reader: &mut BitReader, reference: i32| -> io::Result<i32> {
            Ok(match tables.sv7_dscf.decode(reader)? {
                8 => reader.read_bits(6)? as i32,
                delta => reference.wrapping_add(delta),
            })
        };
        for band in 0..used {
            for channel in 0..2 {
                if self.res[channel][band] == 0 {
                    continue;
                }
                let scf = &mut self.scf[channel][band];
                scf[0] = read_scf(reader, scf[2])?;
                match self.scfi[channel][band] {
                    0 => {
                        scf[1] = read_scf(reader, scf[0])?;
                        scf[2] = read_scf(reader, scf[1])?;
                    }
                    1 => {
                        scf[1] = read_scf(reader, scf[0])?;
                        scf[2] = scf[1];
                    }
                    2 => {
                        scf[1] = scf[0];
                        scf[2] = read_scf(reader, scf[1])?;
                    }
                    _ => {
                        scf[1] = scf[0];
                        scf[2] = scf[1];
                    }
                }
                for value in scf.iter_mut() {
                    if *value > 1024 {
                        *value = 0x8080;
                    }
                }
            }
        }

        // Échantillons quantifiés.
        for band in 0..used {
            for channel in 0..2 {
                let res = self.res[channel][band];
                let mut q = self.q[channel][band];
                match res {
                    -1 => self.noise(&mut q),
                    1 => {
                        let table = &tables.sv7_quant[0][reader.read_bits(1)? as usize];
                        for samples in q.as_chunks_mut::<3>().0 {
                            let index = table.decode(reader)?.clamp(0, 26) as usize;
                            samples.copy_from_slice(&[IDX30[index], IDX31[index], IDX32[index]]);
                        }
                    }
                    2 => {
                        let table = &tables.sv7_quant[1][reader.read_bits(1)? as usize];
                        for samples in q.as_chunks_mut::<2>().0 {
                            let index = table.decode(reader)?.clamp(0, 24) as usize;
                            samples.copy_from_slice(&[IDX50[index], IDX51[index]]);
                        }
                    }
                    3..=7 => {
                        let table = &tables.sv7_quant[res as usize - 1][reader.read_bits(1)? as usize];
                        for sample in &mut q {
                            *sample = table.decode(reader)? as i16;
                        }
                    }
                    8..=17 => {
                        let (bits, offset) = (RES_BITS[res as usize], DC[res as usize + 1]);
                        for sample in &mut q {
                            *sample = (reader.read_bits(bits)? as i32 - offset) as i16;
                        }
                    }
                    _ => {}
                }
                self.q[channel][band] = q;
            }
        }
        Ok(())
    }

    fn read_sv8(&mut self, reader: &mut BitReader, key_frame: bool) -> io::Result<()> {
        const THRESHOLD: [u32; 9] = [0, 0, 3, 0, 0, 1, 3, 4, 8];
        let tables = tables();
        let channels = 2;

        // Nombre de sous-bandes utilisées : absolu sur une trame clé, écart sinon.
        let used = if key_frame {
            read_log(reader, self.max_band as u32 + 1)? as usize
        } else {
            let mut used = self.last_max_band + tables.sv8_bands.decode(reader)? as usize;
            if used > 32 {
                used -= 33;
            }
            used
        };
        if used > BANDS {
            return Err(invalid_data("Trame Musepack SV8 invalide"));
        }
        self.last_max_band = used;

        if used > 0 {
            // Résolutions de la dernière sous-bande vers la première.
            for channel_res in &mut self.res {
                let mut res = tables.sv8_res[0].decode(reader)?;
                if res > 15 {
                    res -= 17;
                }
                channel_res[used - 1] = res;
            }
            for band in (0..used - 1).rev() {
                for channel_res in &mut self.res {
                    let next = channel_res[band + 1];
                    let mut res = tables.sv8_res[usize::from(next > 2)].decode(reader)? + next;
                    if res > 15 {
                        res -= 17;
                    }
                    channel_res[band] = res;
                }
            }
            if self.mid_side {
                // Sous-bandes milieu/côté parmi celles qui portent un signal : leur nombre,
                // puis la combinaison (la plus courte des deux, complétée si besoin).
                let total = (0..used).filter(|&band| self.res[0][band] != 0 || self.res[1][band] != 0).count();
                let count = read_log(reader, total as u32)? as usize;
                let mut flags = 0u32;
                if count != 0 && count != total {
                    flags = read_combination(reader, count.min(total - count), total)?;
                }
                if count * 2 > total {
                    flags = !flags;
                }
                for band in (0..used).rev() {
                    if self.res[0][band] != 0 || self.res[1][band] != 0 {
                        self.ms_flag[band] = flags & 1 != 0;
                        flags >>= 1;
                    }
                }
            }
        }
        for band in used..=self.max_band.min(BANDS - 1) {
            self.res[0][band] = 0;
            self.res[1][band] = 0;
        }
        for res in self.res.iter().flatten() {
            if !(-1..=15).contains(res) {
                return Err(invalid_data("Trame Musepack SV8 invalide"));
            }
        }

        if key_frame {
            self.dscf_flag = [[true; BANDS]; 2];
        }

        // Ordre des facteurs d'échelle, codé conjointement pour les deux canaux.
        for band in 0..used {
            let (left, right) = (self.res[0][band] != 0, self.res[1][band] != 0);
            let count = usize::from(left) + usize::from(right);
            if count > 0 {
                let value = tables.sv8_scfi[count - 1].decode(reader)? as u32;
                if left {
                    self.scfi[0][band] = value >> (2 * (count - 1));
                }
                if right {
                    self.scfi[1][band] = value & 3;
                }
            }
        }

        // Facteurs d'échelle : absolus après une trame clé, puis écarts modulo 128.
        for band in 0..used {
            for channel in 0..channels {
                if self.res[channel][band] == 0 {
                    continue;
                }
                let scfi = self.scfi[channel][band];
                let scf = &mut self.scf[channel][band];
                if self.dscf_flag[channel][band] {
                    scf[0] = reader.read_bits(7)? as i32 - 6;
                    self.dscf_flag[channel][band] = false;
                } else {
                    let mut delta = tables.sv8_dscf[1].decode(reader)?;
                    if delta == 64 {
                        delta += reader.read_bits(6)? as i32;
                    }
                    scf[0] = ((scf[2] - 25 + delta) & 127) - 6;
                }
                for m in 0..2 {
                    if (scfi << m) & 2 == 0 {
                        let mut delta = tables.sv8_dscf[0].decode(reader)?;
                        if delta == 31 {
                            delta = 64 + reader.read_bits(6)? as i32;
                        }
                        scf[m + 1] = ((scf[m] - 25 + delta) & 127) - 6;
                    } else {
                        scf[m + 1] = scf[m];
                    }
                }
            }
        }

        // Échantillons quantifiés.
        for band in 0..used {
            for channel in 0..channels {
                let res = self.res[channel][band];
                let mut q = self.q[channel][band];
                match res {
                    0 => {}
                    -1 => self.noise(&mut q),
                    1 => {
                        // Deux moitiés de 18 : nombre de valeurs non nulles, leurs positions,
                        // puis leurs signes.
                        for half in q.as_chunks_mut::<18>().0 {
                            let count = tables.sv8_q1.decode(reader)? as usize;
                            let mut positions = 0u32;
                            if count > 0 && count < 18 {
                                positions = read_combination(reader, if count <= 9 { count } else { 18 - count }, 18)?;
                            }
                            if count > 9 {
                                positions = !positions;
                            }
                            for sample in half.iter_mut() {
                                *sample = 0;
                                if positions & (1 << 17) != 0 {
                                    *sample = (reader.read_bits(1)? as i16) * 2 - 1;
                                }
                                positions <<= 1;
                            }
                        }
                    }
                    2 => {
                        // Triplets à 5 niveaux, table choisie selon l'énergie récente.
                        const IDX: [[i8; 3]; 125] = triplets();
                        let mut context = 2 * THRESHOLD[2];
                        for samples in q.as_chunks_mut::<3>().0 {
                            let table = &tables.sv8_quant[0][usize::from(context > THRESHOLD[2])];
                            let symbol = table.decode(reader)?.clamp(0, 124) as usize;
                            for (sample, &value) in samples.iter_mut().zip(&IDX[symbol]) {
                                *sample = i16::from(value);
                            }
                            context = (context >> 1) + u32::from(HUFF_Q2_VAR[symbol]);
                        }
                    }
                    3 | 4 => {
                        // Deux valeurs signées de 4 bits par symbole.
                        let table = &tables.sv8_quant[1][res as usize - 3];
                        for pair in q.as_chunks_mut::<2>().0 {
                            let symbol = table.decode(reader)? as u8;
                            pair[0] = i16::from(((symbol << 4) as i8) >> 4);
                            pair[1] = i16::from((symbol as i8) >> 4);
                        }
                    }
                    5..=8 => {
                        let tables_pair = &tables.sv8_quant[res as usize - 3];
                        let threshold = THRESHOLD[res as usize];
                        let mut context = 2 * threshold;
                        for sample in &mut q {
                            *sample = tables_pair[usize::from(context > threshold)].decode(reader)? as i16;
                            context = (context >> 1) + u32::from(sample.unsigned_abs());
                        }
                    }
                    _ => {
                        let extra = res as u32 - 9;
                        let offset = DC[res as usize + 1];
                        for sample in &mut q {
                            let mut value = i32::from(tables.sv8_q9up.decode(reader)? as u8);
                            if extra > 0 {
                                value = (value << extra) | reader.read_bits(extra)? as i32;
                            }
                            *sample = (value - offset) as i16;
                        }
                    }
                }
                self.q[channel][band] = q;
            }
        }
        Ok(())
    }
}

/// Énergie de chaque triplet à 5 niveaux (somme des valeurs absolues), pour le contexte.
const HUFF_Q2_VAR: [u8; 125] = {
    let mut table = [0u8; 125];
    let mut index = 0;
    while index < 125 {
        let triplet = triplet(index);
        table[index] = triplet[0].unsigned_abs() + triplet[1].unsigned_abs() + triplet[2].unsigned_abs();
        index += 1;
    }
    table
};

/// Triplet de valeurs −2 à 2 de rang `index` (premier élément le plus rapide).
const fn triplet(index: usize) -> [i8; 3] {
    [(index % 5) as i8 - 2, ((index / 5) % 5) as i8 - 2, (index / 25) as i8 - 2]
}

const fn triplets() -> [[i8; 3]; 125] {
    let mut table = [[0i8; 3]; 125];
    let mut index = 0;
    while index < 125 {
        table[index] = triplet(index);
        index += 1;
    }
    table
}
