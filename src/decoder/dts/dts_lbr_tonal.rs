//! Partie tonale du LBR (clause 9.6.2) : facteurs d'échelle tonals, composantes de chacun des
//! cinq groupes (tailles de transformée), puis synthèse des fonctions de base dans le spectre
//! de l'IMDCT, sous-trame par sous-trame.

use super::dts_lbr::{
    AMP_MAX, CHANNELS_TOTAL, CHUNK_SCF, CHUNK_TONAL, CHUNK_TONAL_SCF, LbrDecoder, SUBBANDS, TONES,
};
use super::dts_lbr_bits::{CODEBOOKS, LbrBits};
use super::dts_lbr_tables::{CORR_CF, FREQ_TO_SB, FST_AMP, PH0_SHIFT, QUANT_AMP, SYNTH_ENV};
use crate::decoder::invalid_data;
use std::io;
use std::sync::LazyLock;

/// cos(π·i/128), un tour en 256 pas de phase.
static COS_TAB: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| (std::f64::consts::PI * i as f64 / 128.0).cos() as f32)
});

impl LbrDecoder {
    /// Chunk tonal combiné (facteurs d'échelle et/ou cinq groupes), ou facteurs seuls.
    pub(super) fn parse_tonal_chunk(&mut self, bits: &mut LbrBits, id: u8) -> io::Result<()> {
        if id == CHUNK_SCF || id == CHUNK_TONAL_SCF {
            if bits.left() < 36 {
                return Err(invalid_data("Chunk des facteurs tonals trop court"));
            }
            for scf in &mut self.tonal_scf {
                *scf = bits.bits(6) as u8;
            }
        }
        if id == CHUNK_TONAL || id == CHUNK_TONAL_SCF {
            for group in 0..5 {
                self.parse_tonal(bits, group)?;
            }
        }
        Ok(())
    }

    /// Composantes d'un groupe : 2^group sous-trames tonales dans la trame.
    pub(super) fn parse_tonal(&mut self, bits: &mut LbrBits, group: usize) -> io::Result<()> {
        let books = &*CODEBOOKS;
        let mut amp = [0u32; CHANNELS_TOTAL];
        let mut phs = [0u32; CHANNELS_TOTAL];
        let channel_bits = self.channel_bits();
        let mut sf = 0u32;
        while sf < 1 << group {
            let index = (((self.framenum << group) + sf) & 31) as usize;
            self.tonal_bounds[group][index][0] = self.ntones as u16;
            // Fréquence en 1/2^(5-group) de raie, une raie au moins entre deux composantes.
            let mut freq = 0i32;
            let diff = loop {
                freq += 1;
                if bits.left() < 1 {
                    return Err(invalid_data("Chunk tonal trop court"));
                }
                let code = bits.vlc(&books.tnl_grp[group]) as usize;
                let Some(&base) = FST_AMP.get(code) else {
                    return Err(invalid_data("Écart de fréquence tonale invalide"));
                };
                let diff = bits.bits((code >> 2) as u32) + u32::from(base);
                if diff <= 1 {
                    break diff;
                }
                freq += diff as i32 - 2;
                if freq >> (5 - group) > self.nsubbands as i32 * 4 - 6 {
                    return Err(invalid_data("Raie tonale hors du spectre"));
                }
                // Canal principal, puis écarts des autres canaux.
                let main = bits.bits(channel_bits) as usize;
                let main_amp = bits
                    .vlc(&books.tnl_scf)
                    .wrapping_add(u32::from(
                        self.tonal_scf[usize::from(FREQ_TO_SB[(freq >> (7 - group)) as usize])],
                    ))
                    .wrapping_add(self.limited_range as u32)
                    .wrapping_sub(2);
                amp[main] = if main_amp < AMP_MAX { main_amp } else { 0 };
                phs[main] = bits.bits(3);
                for ch in 0..self.nchannels_total {
                    if ch == main {
                        continue;
                    }
                    if bits.bit() {
                        amp[ch] = amp[main].wrapping_sub(bits.vlc(&books.damp));
                        phs[ch] = phs[main].wrapping_sub(bits.vlc(&books.dph));
                    } else {
                        amp[ch] = 0;
                        phs[ch] = 0;
                    }
                }
                if amp[main] == 0 {
                    continue;
                }
                let tone = &mut self.tones[self.ntones];
                self.ntones = (self.ntones + 1) & (TONES - 1);
                tone.x_freq = (freq >> (5 - group)) as u8;
                tone.f_delt = ((freq & ((1 << (5 - group)) - 1)) << group) as u8;
                tone.ph_rot =
                    (256 - i32::from(tone.x_freq & 1) * 128 - i32::from(tone.f_delt) * 4) as u8;
                let ph_rot = i32::from(tone.ph_rot);
                let shift =
                    i32::from(PH0_SHIFT[usize::from(tone.x_freq & 3) * 2 + (freq & 1) as usize])
                        - ((ph_rot << (5 - group)) - ph_rot);
                for ch in 0..self.nchannels {
                    tone.amp[ch] = if amp[ch] < AMP_MAX { amp[ch] as u8 } else { 0 };
                    tone.phs[ch] = 128u32
                        .wrapping_sub(phs[ch].wrapping_mul(32))
                        .wrapping_add(shift as u32) as u8;
                }
            };
            self.tonal_bounds[group][index][1] = self.ntones as u16;
            sf += if diff != 0 { 8 } else { 1 };
        }
        Ok(())
    }

    /// Ajoute à `values` les composantes d'un groupe pour une sous-trame tonale, pondérées par
    /// l'enveloppe `synth_index` (négative : rien).
    fn synth_tones(
        &mut self,
        ch: usize,
        values: &mut [f32; SUBBANDS * 4],
        group: usize,
        group_sf: usize,
        synth_index: i32,
    ) {
        if synth_index < 0 {
            return;
        }
        let envelope = SYNTH_ENV[synth_index as usize];
        let start = usize::from(self.tonal_bounds[group][group_sf][0]);
        let count =
            (usize::from(self.tonal_bounds[group][group_sf][1]).wrapping_sub(start)) & (TONES - 1);
        let cos = &*COS_TAB;
        for i in 0..count {
            let tone = &mut self.tones[(start + i) & (TONES - 1)];
            let phase = tone.phs[ch];
            tone.phs[ch] = phase.wrapping_add(tone.ph_rot);
            let level = usize::from(tone.amp[ch]);
            if level == 0 {
                continue;
            }
            let amp = envelope * QUANT_AMP[level];
            let c = amp * cos[usize::from(phase)];
            let s = amp * cos[usize::from(phase.wrapping_add(64))];
            let cf = &CORR_CF[usize::from(tone.f_delt & 31)];
            let x = usize::from(tone.x_freq);
            // Raies x-5 à x+5 ; près de l'origine, les raies d'index négatif sont repliées
            // (index -1 - k) pour x de 1 à 4.
            let terms = [-s, c, s, -c, -s, c, s, -c, -s, c, s];
            if (5..=SUBBANDS * 4 - 6).contains(&x) {
                let lines: &mut [f32; 11] = (&mut values[x - 5..x + 6]).try_into().unwrap();
                for k in 0..11 {
                    lines[k] += cf[k] * terms[k];
                }
                continue;
            }
            if (1..5).contains(&x) {
                for k in 0..5 - x {
                    values[4 - x - k] += cf[k] * terms[k];
                }
            }
            let first = if x >= 5 {
                0
            } else if x == 0 {
                5
            } else {
                5 - x
            };
            for k in first..11 {
                if let Some(line) = values.get_mut(x + k - 5) {
                    *line += cf[k] * terms[k];
                }
            }
        }
    }

    /// Toutes les composantes pour la sous-trame `sf` des résidus (décalage de 22 sous-trames
    /// entre parties tonale et résiduelle).
    pub(super) fn base_func_synth(&mut self, ch: usize, values: &mut [f32; SUBBANDS * 4], sf: i32) {
        for group in 0..5 {
            let group_sf = ((self.framenum as i32) << group) + ((sf - 22) >> (5 - group));
            let synth_index = ((((sf - 22) & 31) << group) & 31) + (1 << group) - 1;
            self.synth_tones(
                ch,
                values,
                group,
                ((group_sf - 1) & 31) as usize,
                30 - synth_index,
            );
            self.synth_tones(ch, values, group, (group_sf & 31) as usize, synth_index);
        }
    }
}
