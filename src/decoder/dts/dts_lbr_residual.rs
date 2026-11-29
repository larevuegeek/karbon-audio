//! Lecture des résidus LBR (clause 9.6.3) : grilles de facteurs d'échelle (grille 1 grossière,
//! grilles 2 et 3 de détail), profil de quantification, coefficients de prédiction et
//! échantillons des sous-bandes. Un chunk tronqué s'arrête à un point de contrôle : les
//! facteurs absents restent nuls et les échantillons absents sont tirés au hasard.

use super::dts_lbr::{LbrDecoder, TIME_SAMPLES, ts_base};
use super::dts_lbr_bits::{CODEBOOKS, LbrBits};
use super::dts_lbr_tables::{
    GRID_1_TO_SCF, GRID_2_TO_SCF, RSD_LEVEL_2A, RSD_LEVEL_2B, RSD_LEVEL_3, RSD_LEVEL_5,
    RSD_LEVEL_8, RSD_LEVEL_16, RSD_PACK_3_IN_7, RSD_PACK_5_IN_8, SB_REORDER, SCF_TO_GRID_1,
    SCF_TO_GRID_2, ST_COEFF,
};
use crate::decoder::invalid_data;
use std::io;
use std::sync::LazyLock;

/// Coefficients de réflexion des prédicteurs, codés sur 4 bits.
static LPC_TAB: LazyLock<[f32; 16]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let step = std::f64::consts::PI / if i < 8 { 17.0 } else { 15.0 };
        ((i as f64 - 8.0) * step).sin() as f32
    })
});

/// Huit facteurs d'échelle d'une bande : premier point, puis distances et points suivants
/// (codés en écarts signés), interpolés linéairement.
fn parse_scale_factors(bits: &mut LbrBits, scf: &mut [u8; 8]) -> io::Result<()> {
    let books = &*CODEBOOKS;
    if bits.exhausted(20) {
        return Ok(());
    }
    let mut prev = bits.vlc(&books.fst_rsd_amp) as i32;
    let mut next = prev;
    let mut sf = 0;
    while sf < 7 {
        scf[sf] = prev as u8;
        if bits.exhausted(20) {
            return Ok(());
        }
        let dist = bits.vlc(&books.rsd_apprx) as usize + 1;
        if dist > 7 - sf {
            return Err(invalid_data("Distance de facteurs LBR invalide"));
        }
        if bits.exhausted(20) {
            return Ok(());
        }
        let code = bits.vlc(&books.rsd_amp) as i32;
        next = if code & 1 != 0 {
            prev + ((code + 1) >> 1)
        } else {
            prev - (code >> 1)
        };
        match dist {
            2 => {
                scf[sf + 1] = if next > prev {
                    prev + ((next - prev) >> 1)
                } else {
                    prev - ((prev - next) >> 1)
                } as u8;
            }
            4 => {
                for (k, weight) in [(1, 1), (2, 2), (3, 3)] {
                    scf[sf + k] = if next > prev {
                        prev + (((next - prev) * weight) >> 2)
                    } else {
                        prev - (((prev - next) * weight) >> 2)
                    } as u8;
                }
            }
            _ => {
                for i in 1..dist {
                    scf[sf + i] = (prev + (next - prev) * i as i32 / dist as i32) as u8;
                }
            }
        }
        prev = next;
        sf += dist;
    }
    scf[sf] = next as u8;
    Ok(())
}

/// Coefficient de stéréo partielle : écart signé autour de 16.
fn parse_st_code(bits: &mut LbrBits, min_v: u32) -> u8 {
    let v = bits.vlc(&CODEBOOKS.st_grid).wrapping_add(min_v);
    let v = if v & 1 != 0 {
        16u32.wrapping_add(v >> 1)
    } else {
        16u32.wrapping_sub(v >> 1)
    };
    if v as usize >= ST_COEFF.len() {
        16
    } else {
        v as u8
    }
}

/// Réflexion → forme directe (récursion de Levinson).
fn convert_lpc(coeff: &mut [f32; 8], codes: &[u32]) {
    let table = &*LPC_TAB;
    for i in 0..8 {
        let rc = table[codes[i] as usize];
        for j in 0..i.div_ceil(2) {
            let tmp1 = coeff[j];
            let tmp2 = coeff[i - j - 1];
            coeff[j] = tmp1 + rc * tmp2;
            coeff[i - j - 1] = tmp2 + rc * tmp1;
        }
        coeff[i] = rc;
    }
}

impl LbrDecoder {
    /// Bruit de remplissage d'une sous-bande (générateur congruentiel de la référence).
    pub(super) fn lbr_rand(&mut self, sb: usize) -> f32 {
        self.rand = self.rand.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        self.rand as i32 as f32 * self.sb_scf[sb]
    }

    /// Chunk de la grille 1 : facteurs des bandes 2 et suivantes, moyennes de la grille 3,
    /// stéréo partielle.
    pub(super) fn parse_grid_1_chunk(
        &mut self,
        bits: &mut LbrBits,
        ch1: usize,
        ch2: usize,
    ) -> io::Result<()> {
        let books = &*CODEBOOKS;
        let bands = usize::from(SCF_TO_GRID_1[self.nsubbands - 1]) + 1;
        for sb in 2..bands {
            parse_scale_factors(bits, &mut self.grid_1_scf[ch1][sb])?;
            if ch1 != ch2 && usize::from(GRID_1_TO_SCF[sb]) < self.min_mono_subband {
                parse_scale_factors(bits, &mut self.grid_1_scf[ch2][sb])?;
            }
        }
        // Chunk parfois plus court qu'annoncé par sa structure.
        if bits.left() < 1 {
            return Ok(());
        }
        for sb in 0..self.nsubbands - 4 {
            self.grid_3_avg[ch1][sb] = (bits.vlc(&books.avg_g3) as i32 - 16) as i8;
            if ch1 != ch2 {
                self.grid_3_avg[ch2][sb] = if sb + 4 < self.min_mono_subband {
                    (bits.vlc(&books.avg_g3) as i32 - 16) as i8
                } else {
                    self.grid_3_avg[ch1][sb]
                };
            }
        }
        if bits.left() < 0 {
            return Err(invalid_data("Chunk de la grille 1 trop court"));
        }
        if ch1 != ch2 {
            if bits.exhausted(8) {
                return Ok(());
            }
            let min_v = [bits.bits(4), bits.bits(4)];
            let bands = (self.nsubbands - self.min_mono_subband).div_ceil(4);
            for sb in 0..bands {
                for (stereo, &min_v) in self.part_stereo[ch1..=ch2].iter_mut().zip(&min_v) {
                    for coefficient in &mut stereo[sb][1..] {
                        *coefficient = parse_st_code(bits, min_v);
                    }
                }
            }
            if bits.left() >= 0 {
                self.part_stereo_pres |= 1 << ch1;
            }
        }
        // Information spatiale basse résolution : non décodée, comme la référence.
        Ok(())
    }

    /// Facteurs de la grille 1 et moyennes de la grille 3 propres au second canal.
    fn parse_grid_1_sec_ch(&mut self, bits: &mut LbrBits, ch2: usize) -> io::Result<()> {
        let bands = usize::from(SCF_TO_GRID_1[self.nsubbands - 1]) + 1;
        for sb in 2..bands {
            if usize::from(GRID_1_TO_SCF[sb]) >= self.min_mono_subband {
                parse_scale_factors(bits, &mut self.grid_1_scf[ch2][sb])?;
            }
        }
        for sb in 0..self.nsubbands - 4 {
            if sb + 4 >= self.min_mono_subband {
                if bits.exhausted(20) {
                    return Ok(());
                }
                self.grid_3_avg[ch2][sb] = (bits.vlc(&CODEBOOKS.avg_g3) as i32 - 16) as i8;
            }
        }
        Ok(())
    }

    /// Facteurs de la grille 3 d'une sous-bande (une fois par trame et par canal).
    fn parse_grid_3(&mut self, bits: &mut LbrBits, ch1: usize, ch2: usize, sb: usize, flag: bool) {
        for ch in ch1..=ch2 {
            if (ch != ch1 && sb + 4 >= self.min_mono_subband) != flag {
                continue;
            }
            if self.grid_3_pres[ch] & (1 << sb) != 0 {
                continue;
            }
            for scf in &mut self.grid_3_scf[ch][sb] {
                if bits.exhausted(20) {
                    return;
                }
                *scf = (bits.vlc(&CODEBOOKS.grid_3) as i32 - 16) as i8;
            }
            self.grid_3_pres[ch] |= 1 << sb;
        }
    }

    /// Échantillons d'une sous-bande d'un canal ; la fin absente est tirée au hasard. Avec
    /// `flag` (sous-bande mono du second canal), une sous-bande incomplète est abandonnée.
    fn parse_ch(&mut self, bits: &mut LbrBits, ch: usize, sb: usize, quant_level: u8, flag: bool) {
        let base = ts_base(ch, sb);
        if bits.exhausted(20) {
            return;
        }
        let coding_method = bits.bit();
        let left = |bits: &LbrBits| bits.left().max(0) as usize;
        let samples = &mut self.time_samples[base..base + TIME_SAMPLES + 8];
        let mut i;
        match quant_level {
            1 => {
                let blocks = (left(bits) / 8).min(TIME_SAMPLES / 8);
                for block in 0..blocks {
                    let code = bits.bits(8);
                    for j in 0..8 {
                        samples[block * 8 + j] = RSD_LEVEL_2A[((code >> j) & 1) as usize];
                    }
                }
                i = blocks * 8;
            }
            2 if coding_method => {
                i = 0;
                while i < TIME_SAMPLES && bits.left() >= 2 {
                    samples[i] = if bits.bit() {
                        RSD_LEVEL_2B[bits.bits(1) as usize]
                    } else {
                        0.0
                    };
                    i += 1;
                }
            }
            2 => {
                let blocks = (left(bits) / 8).min(TIME_SAMPLES.div_ceil(5));
                for block in 0..blocks {
                    let code = RSD_PACK_5_IN_8[bits.bits(8) as usize];
                    for j in 0..5 {
                        samples[block * 5 + j] = RSD_LEVEL_3[usize::from((code >> (j * 2)) & 3)];
                    }
                }
                i = blocks * 5;
            }
            3 => {
                let blocks = (left(bits) / 7).min(TIME_SAMPLES.div_ceil(3));
                for block in 0..blocks {
                    let code = bits.bits(7) as usize;
                    for j in 0..3 {
                        samples[block * 3 + j] = RSD_LEVEL_5[usize::from(RSD_PACK_3_IN_7[code][j])];
                    }
                }
                i = blocks * 3;
            }
            4 => {
                i = 0;
                while i < TIME_SAMPLES && bits.left() >= 6 {
                    let code = bits.symbol(&CODEBOOKS.rsd).unwrap_or(0);
                    samples[i] = RSD_LEVEL_8[code as usize & 7];
                    i += 1;
                }
            }
            _ => {
                let blocks = (left(bits) / 4).min(TIME_SAMPLES);
                for sample in &mut samples[..blocks] {
                    *sample = RSD_LEVEL_16[bits.bits(4) as usize];
                }
                i = blocks;
            }
        }
        if flag && bits.left() < 20 {
            return;
        }
        while i < TIME_SAMPLES {
            let value = self.lbr_rand(sb);
            self.time_samples[base + i] = value;
            i += 1;
        }
        self.ch_pres[ch] |= 1 << sb;
    }

    /// Échantillons des sous-bandes `start..end` (rangées dans l'ordre transmis), avec les
    /// facteurs de la grille 3 et les indicateurs du second canal qu'ils précèdent.
    fn parse_ts(
        &mut self,
        bits: &mut LbrBits,
        ch1: usize,
        ch2: usize,
        start: usize,
        end: usize,
        flag: bool,
    ) -> io::Result<()> {
        for sb in start..end {
            let sb_reorder = if sb < 6 {
                sb
            } else if flag && sb < self.max_mono_subband {
                usize::from(self.sb_indices[sb])
            } else {
                if bits.exhausted(28) {
                    break;
                }
                let index = (bits.bits(self.limited_range as u32 + 3) as usize).max(6);
                self.sb_indices[sb] = index as u8;
                index
            };
            if sb_reorder >= self.nsubbands {
                return Err(invalid_data("Sous-bande LBR invalide"));
            }
            if sb == 12 {
                for sb_g3 in 0..self.g3_avg_only_start_sb.saturating_sub(4) {
                    self.parse_grid_3(bits, ch1, ch2, sb_g3, flag);
                }
            } else if sb < 12 && sb_reorder >= 4 {
                self.parse_grid_3(bits, ch1, ch2, sb_reorder - 4, flag);
            }
            if ch1 != ch2 {
                if bits.exhausted(20) {
                    break;
                }
                if !flag || sb_reorder >= self.max_mono_subband {
                    self.sec_ch_sbms[ch1 / 2][sb_reorder] = bits.bits(8) as u8;
                }
                if flag && sb_reorder >= self.min_mono_subband {
                    self.sec_ch_lrms[ch1 / 2][sb_reorder] = bits.bits(8) as u8;
                }
            }
            let quant_level = self.quant_levels[ch1 / 2][sb];
            if quant_level == 0 {
                return Err(invalid_data("Niveau de quantification LBR absent"));
            }
            if sb < self.max_mono_subband && sb_reorder >= self.min_mono_subband {
                if !flag {
                    self.parse_ch(bits, ch1, sb_reorder, quant_level, false);
                } else if ch1 != ch2 {
                    self.parse_ch(bits, ch2, sb_reorder, quant_level, true);
                }
            } else {
                self.parse_ch(bits, ch1, sb_reorder, quant_level, false);
                if ch1 != ch2 {
                    self.parse_ch(bits, ch2, sb_reorder, quant_level, false);
                }
            }
        }
        Ok(())
    }

    /// Prédicteurs des sous-bandes `start..end` : deux jeux pour les deux premières, un pour
    /// la troisième.
    fn parse_lpc(&mut self, bits: &mut LbrBits, ch1: usize, ch2: usize, start: usize, end: usize) {
        let f = (self.framenum & 1) as usize;
        let mut codes = [0u32; 16];
        for sb in start..end {
            let count = if sb < 2 { 16 } else { 8 };
            for coefficients in &mut self.lpc_coeff[f][ch1..=ch2] {
                if bits.exhausted(4 * count) {
                    return;
                }
                for code in &mut codes[..count] {
                    *code = bits.bits(4);
                }
                for (set, codes) in coefficients[sb]
                    .iter_mut()
                    .zip(codes[..count].as_chunks::<8>().0)
                {
                    convert_lpc(set, codes);
                }
            }
        }
    }

    /// Chunk des grilles haute résolution : profil de quantification, prédicteurs et
    /// échantillons des deux premières sous-bandes, puis leurs facteurs de la grille 1.
    pub(super) fn parse_high_res_grid(
        &mut self,
        bits: &mut LbrBits,
        ch1: usize,
        ch2: usize,
    ) -> io::Result<()> {
        let profile = bits.bits(8) as i32;
        let level = (profile >> 3) & 7;
        let steepness = profile >> 6;
        let max_sb = (profile & 7) as usize;
        let mut levels = [0u8; 32];
        for (sb, quant) in levels.iter_mut().enumerate().take(self.nsubbands) {
            let f = sb as i32 * self.limited_rate / self.nsubbands as i32;
            let a = 18_000 / (12 * f / 1000 + 100 + 40 * steepness) + 20 * level;
            *quant = match a {
                ..=95 => 1,
                96..=140 => 2,
                141..=180 => 3,
                181..=230 => 4,
                _ => 5,
            };
        }
        for sb in 0..self.nsubbands {
            self.quant_levels[ch1 / 2][sb] = if sb < 8 {
                levels[usize::from(SB_REORDER[max_sb][sb])]
            } else {
                levels[sb]
            };
        }
        self.parse_lpc(bits, ch1, ch2, 0, 2);
        self.parse_ts(bits, ch1, ch2, 0, 2, false)?;
        for sb in 0..2 {
            for scf in &mut self.grid_1_scf[ch1..=ch2] {
                parse_scale_factors(bits, &mut scf[sb])?;
            }
        }
        Ok(())
    }

    /// Facteurs de la grille 2, par groupes de huit (bit de présence de chaque groupe).
    fn parse_grid_2(
        &mut self,
        bits: &mut LbrBits,
        ch1: usize,
        ch2: usize,
        start: usize,
        end: usize,
        flag: bool,
    ) {
        let bands = usize::from(SCF_TO_GRID_2[self.nsubbands - 1]) + 1;
        for sb in start..end.min(bands) {
            for ch in ch1..=ch2 {
                if (ch != ch1 && usize::from(GRID_2_TO_SCF[sb]) >= self.min_mono_subband) != flag {
                    if !flag {
                        self.grid_2_scf[ch][sb] = self.grid_2_scf[ch1][sb];
                    }
                    continue;
                }
                let scf = &mut self.grid_2_scf[ch][sb];
                for group in 0..8 {
                    if bits.left() < 1 {
                        scf[group * 8..].fill(0);
                        break;
                    }
                    if bits.bit() {
                        for j in 0..8 {
                            if bits.exhausted(20) {
                                break;
                            }
                            scf[group * 8 + j] = bits.vlc(&CODEBOOKS.grid_2) as u8;
                        }
                    } else {
                        scf[group * 8..group * 8 + 8].fill(0);
                    }
                }
            }
        }
    }

    /// Première partie des échantillons : prédicteur de la troisième sous-bande, sous-bandes
    /// 2 à 5 et première bande de la grille 2.
    pub(super) fn parse_ts1_chunk(
        &mut self,
        bits: &mut LbrBits,
        ch1: usize,
        ch2: usize,
    ) -> io::Result<()> {
        self.parse_lpc(bits, ch1, ch2, 2, 3);
        self.parse_ts(bits, ch1, ch2, 2, 4, false)?;
        self.parse_grid_2(bits, ch1, ch2, 0, 1, false);
        self.parse_ts(bits, ch1, ch2, 4, 6, false)
    }

    /// Seconde partie : reste de la grille 2, sous-bandes stéréo puis mono.
    pub(super) fn parse_ts2_chunk(
        &mut self,
        bits: &mut LbrBits,
        ch1: usize,
        ch2: usize,
    ) -> io::Result<()> {
        self.parse_grid_2(bits, ch1, ch2, 1, 3, false);
        self.parse_ts(bits, ch1, ch2, 6, self.max_mono_subband, false)?;
        if ch1 != ch2 {
            self.parse_grid_1_sec_ch(bits, ch2)?;
            self.parse_grid_2(bits, ch1, ch2, 0, 3, true);
        }
        self.parse_ts(bits, ch1, ch2, self.min_mono_subband, self.nsubbands, true)
    }
}
