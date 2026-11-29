//! Décodeur CELP bande étroite de Speex (8 kHz, trames de 160 échantillons, 4 sous-trames,
//! LPC d'ordre 10), seul ou comme bande basse des modes larges. Portage de `nb_decode` de
//! libspeex, sans le masquage des pertes (les paquets sont toujours présents).

use super::speex_bits::SpeexBits;
use super::speex_dsp::{bw_lpc, compute_rms, highpass, iir_mem16, multicomb, sanitize, speex_rand};
use super::speex_lsp::{lsp_interpolate, lsp_to_lpc, lsp_unquant};
use super::speex_modes::{NARROWBAND_SUBMODES, gain_3tap_to_1tap, innovation_unquant, pitch_unquant};
use crate::decoder::invalid_data;
use std::io;

pub(super) const FRAME: usize = 160;
const SUBFRAME: usize = 40;
const SUBFRAMES: usize = 4;
const ORDER: usize = 10;
const PITCH_START: usize = 17;
const PITCH_END: usize = 144;
/// Historique de l'excitation : deux hauteurs maximales, une sous-trame et une marge.
const BUFFER: usize = FRAME + 2 * PITCH_END + SUBFRAME + 12;
/// Début de la trame courante dans le tampon d'excitation.
const EXC: usize = 2 * PITCH_END + SUBFRAME + 6;
const LSP_MARGIN: f32 = 0.002;

const GAIN_SCALE3: [f32; 8] = [0.061130, 0.163546, 0.310413, 0.428220, 0.555887, 0.719055, 0.938694, 1.326874];
const GAIN_SCALE1: [f32; 2] = [0.70469, 1.05127];
/// Bits d'une trame de bande haute, pour la sauter (décodage d'un flux large en bande étroite).
const WIDEBAND_SKIP: [usize; 8] = [0, 36, 112, 192, 352, 0, 0, 0];

/// Issue du décodage d'une trame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Frame {
    Decoded,
    /// Plus de trame dans le paquet (terminateur ou bits épuisés).
    End,
}

/// Requête stéréo intégrée au flux : signe et exposant de l'équilibre, indice du rapport
/// d'énergie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StereoRequest {
    pub negative: bool,
    pub exponent: u32,
    pub ratio: u32,
}

pub(super) struct NarrowbandDecoder {
    exc_buf: [f32; BUFFER],
    old_qlsp: [f32; ORDER],
    interp_qlpc: [f32; ORDER],
    mem_sp: [f32; ORDER],
    mem_hp: [f32; 2],
    pi_gain: [f32; SUBFRAMES],
    first: bool,
    seed: u32,
    /// Bande basse d'un mode large (passe-haut différent).
    wideband: bool,
    enhancement: bool,
    dtx: bool,
    voc_m1: f32,
    voc_m2: f32,
    voc_mean: f32,
    voc_offset: i32,
    /// Dernière requête stéréo lue, appliquée par l'appelant.
    pub(super) stereo: Option<StereoRequest>,
}

impl NarrowbandDecoder {
    pub(super) fn new(wideband: bool) -> Self {
        Self {
            exc_buf: [0.0; BUFFER],
            old_qlsp: [0.0; ORDER],
            interp_qlpc: [0.0; ORDER],
            mem_sp: [0.0; ORDER],
            mem_hp: [0.0; 2],
            pi_gain: [0.0; SUBFRAMES],
            first: true,
            seed: 1000,
            wideband,
            enhancement: true,
            dtx: false,
            voc_m1: 0.0,
            voc_m2: 0.0,
            voc_mean: 0.0,
            voc_offset: 0,
            stereo: None,
        }
    }

    /// Gain du filtre LPC à la fréquence de Nyquist, par sous-trame.
    pub(super) fn pi_gain(&self) -> [f32; SUBFRAMES] {
        self.pi_gain
    }

    /// Énergie efficace de l'excitation de chaque sous-trame.
    pub(super) fn exc_rms(&self) -> [f32; SUBFRAMES] {
        std::array::from_fn(|sub| compute_rms(&self.exc_buf[EXC + sub * SUBFRAME..][..SUBFRAME]))
    }

    pub(super) fn dtx(&self) -> bool {
        self.dtx
    }

    /// Bits d'une couche large bande ignorée (−1 : mode invalide).
    fn skip_wideband(bits: &mut SpeexBits) -> io::Result<()> {
        let submode = bits.unpack(3) as usize;
        match WIDEBAND_SKIP[submode].checked_sub(4) {
            Some(advance) => {
                bits.advance(advance);
                Ok(())
            }
            None => Err(invalid_data("Mode Speex invalide")),
        }
    }

    /// Lit le numéro de sous-mode, après les requêtes intégrées et les couches larges.
    fn read_submode(&mut self, bits: &mut SpeexBits) -> io::Result<Option<usize>> {
        loop {
            if bits.remaining() < 5 {
                return Ok(None);
            }
            if bits.unpack(1) != 0 {
                Self::skip_wideband(bits)?;
                if bits.remaining() < 5 {
                    return Ok(None);
                }
                if bits.unpack(1) != 0 {
                    Self::skip_wideband(bits)?;
                    if bits.unpack(1) != 0 {
                        return Err(invalid_data("Plus de deux couches larges Speex"));
                    }
                }
            }
            if bits.remaining() < 4 {
                return Ok(None);
            }
            match bits.unpack(4) {
                15 => return Ok(None),
                // Requête intégrée : seule la stéréo est interprétée, les autres sont sautées.
                14 => {
                    let id = bits.unpack(4);
                    if id == 9 {
                        let negative = bits.unpack(1) != 0;
                        let exponent = bits.unpack(5);
                        let ratio = bits.unpack(2);
                        self.stereo = Some(StereoRequest { negative, exponent, ratio });
                    } else {
                        bits.advance(match id {
                            0..2 => 1,
                            2..8 => 4,
                            8..10 => 8,
                            10..12 => 16,
                            12..14 => 32,
                            _ => 64,
                        });
                    }
                }
                // Requête de l'application : sautée.
                13 => {
                    let size = bits.unpack(4) as usize;
                    bits.advance(5 + 8 * size);
                }
                mode @ 0..=8 => return Ok(Some(mode as usize)),
                _ => return Err(invalid_data("Mode Speex invalide")),
            }
        }
    }

    /// Décode une trame dans `out` (160 échantillons) ; l'innovation de chaque échantillon est
    /// recopiée dans `innovation` (bande haute repliée des modes larges).
    pub(super) fn decode(&mut self, bits: &mut SpeexBits, out: &mut [f32], innovation: &mut [f32]) -> io::Result<Frame> {
        let Some(mode) = self.read_submode(bits)? else {
            return Ok(Frame::End);
        };
        self.exc_buf.copy_within(FRAME..BUFFER, 0);

        let Some(submode) = NARROWBAND_SUBMODES[mode] else {
            // Trame vide : bruit à l'énergie de l'excitation, filtre élargi.
            let mut lpc = [0f32; ORDER];
            bw_lpc(0.93, &self.interp_qlpc, &mut lpc);
            let gain = compute_rms(&self.exc_buf[EXC..EXC + FRAME]);
            for value in &mut self.exc_buf[EXC..EXC + FRAME] {
                *value = speex_rand(gain, &mut self.seed);
            }
            self.first = true;
            iir_mem16(Some(&self.exc_buf[EXC..EXC + FRAME]), &mut out[..FRAME], &lpc, &mut self.mem_sp);
            return Ok(Frame::Decoded);
        };

        let mut qlsp = [0f32; ORDER];
        lsp_unquant(submode.lsp, &mut qlsp, bits);
        if self.first {
            self.old_qlsp = qlsp;
        }
        let mut ol_pitch = 0;
        if submode.lbr_pitch != -1 {
            ol_pitch = PITCH_START + bits.unpack(7) as usize;
        }
        let mut ol_pitch_coef = 0f32;
        if submode.forced_pitch_gain {
            ol_pitch_coef = (0.066667 * f64::from(bits.unpack(4))) as f32;
        }
        let ol_gain = (f64::from(bits.unpack(5)) / 3.5).exp() as f32;
        if mode == 1 {
            self.dtx = bits.unpack(4) == 15;
        } else {
            self.dtx = false;
        }

        let pitch_model = submode.pitch.ok_or_else(|| invalid_data("Sous-mode Speex sans hauteur"))?;
        let innovation_model = submode.innovation.ok_or_else(|| invalid_data("Sous-mode Speex sans innovation"))?;
        let mut best_pitch = 40usize;
        let mut best_pitch_gain = 0f32;
        let mut exc32 = [0f32; SUBFRAME];
        let mut innov = [0f32; SUBFRAME];
        for sub in 0..SUBFRAMES {
            let offset = SUBFRAME * sub;
            let base = EXC + offset;
            self.exc_buf[base..base + SUBFRAME].fill(0.0);

            let (pit_min, _pit_max) = match submode.lbr_pitch {
                -1 => (PITCH_START, PITCH_END),
                0 => (ol_pitch, ol_pitch),
                margin => {
                    let margin = margin as usize;
                    ((ol_pitch + 1).saturating_sub(margin).max(PITCH_START), (ol_pitch + margin).min(PITCH_END))
                }
            };
            let (pitch, pitch_gain) = pitch_unquant(pitch_model, &mut self.exc_buf, base, &mut exc32, pit_min, ol_pitch_coef, bits);
            sanitize(&mut exc32, -32000.0, 32000.0);
            let tmp = gain_3tap_to_1tap(&pitch_gain);
            let (pitch_i, best_i) = (pitch as i64, best_pitch as i64);
            let multiple_of_best = (2 * best_i - pitch_i).abs() < 3 || (3 * best_i - pitch_i).abs() < 4 || (4 * best_i - pitch_i).abs() < 5;
            if (tmp > best_pitch_gain && (2 * best_i - pitch_i).abs() >= 3 && (3 * best_i - pitch_i).abs() >= 4 && (4 * best_i - pitch_i).abs() >= 5)
                || (f64::from(tmp) > 0.6 * f64::from(best_pitch_gain)
                    && ((best_i - 2 * pitch_i).abs() < 3 || (best_i - 3 * pitch_i).abs() < 4 || (best_i - 4 * pitch_i).abs() < 5))
                || (0.67 * f64::from(tmp) > f64::from(best_pitch_gain) && multiple_of_best)
            {
                best_pitch = pitch;
                if tmp > best_pitch_gain {
                    best_pitch_gain = tmp;
                }
            }

            innov.fill(0.0);
            let ener = match submode.subframe_gain {
                3 => GAIN_SCALE3[bits.unpack(3) as usize] * ol_gain,
                1 => GAIN_SCALE1[bits.unpack(1) as usize] * ol_gain,
                _ => ol_gain,
            };
            innovation_unquant(innovation_model, &mut innov, bits, &mut self.seed);
            for value in &mut innov {
                *value *= ener;
            }
            if submode.double_codebook {
                let mut innov2 = [0f32; SUBFRAME];
                innovation_unquant(innovation_model, &mut innov2, bits, &mut self.seed);
                let scale = 0.454545f32 * ener;
                for (value, extra) in innov.iter_mut().zip(innov2) {
                    *value += scale * extra;
                }
            }
            for i in 0..SUBFRAME {
                self.exc_buf[base + i] = exc32[i] + innov[i];
            }
            innovation[offset..offset + SUBFRAME].copy_from_slice(&innov);

            if mode == 1 {
                self.vocoder(base, ol_pitch, ol_pitch_coef, ol_gain, &innov);
            }
        }

        if self.enhancement && submode.comb_gain > 0.0 {
            let half = 2 * SUBFRAME;
            multicomb(&self.exc_buf, EXC - SUBFRAME, &mut out[..half], half, best_pitch, 40, submode.comb_gain);
            multicomb(&self.exc_buf, EXC + SUBFRAME, &mut out[half..FRAME], half, best_pitch, 40, submode.comb_gain);
        } else {
            out[..FRAME].copy_from_slice(&self.exc_buf[EXC - SUBFRAME..EXC - SUBFRAME + FRAME]);
        }

        let mut interp_qlsp = [0f32; ORDER];
        let mut ak = [0f32; ORDER];
        for sub in 0..SUBFRAMES {
            lsp_interpolate(&self.old_qlsp, &qlsp, &mut interp_qlsp, sub, SUBFRAMES, LSP_MARGIN);
            lsp_to_lpc(&interp_qlsp, &mut ak);
            let mut pi_gain = 1f32;
            for i in (0..ORDER).step_by(2) {
                pi_gain += ak[i + 1] - ak[i];
            }
            self.pi_gain[sub] = pi_gain;
            iir_mem16(None, &mut out[sub * SUBFRAME..(sub + 1) * SUBFRAME], &self.interp_qlpc, &mut self.mem_sp);
            self.interp_qlpc = ak;
        }
        highpass(&mut out[..FRAME], if self.wideband { 3 } else { 1 }, &mut self.mem_hp);
        self.old_qlsp = qlsp;
        self.first = false;
        Ok(Frame::Decoded)
    }

    /// Sous-mode 1 : excitation d'impulsions à la hauteur, mêlée au bruit.
    fn vocoder(&mut self, base: usize, ol_pitch: usize, ol_pitch_coef: f32, ol_gain: f32, innov: &[f32; SUBFRAME]) {
        let g = (1.5f32 * (ol_pitch_coef - 0.2)).clamp(0.0, 1.0);
        let exc = &mut self.exc_buf[base..base + SUBFRAME];
        exc.fill(0.0);
        let pulse = (f64::from(2 * ol_pitch as u32)).sqrt() as f32 * (g * ol_gain);
        while self.voc_offset < SUBFRAME as i32 {
            if self.voc_offset >= 0 {
                exc[self.voc_offset as usize] = pulse;
            }
            // Hauteur nulle (flux altéré) : une seule impulsion.
            self.voc_offset += (ol_pitch as i32).max(1);
        }
        self.voc_offset -= SUBFRAME as i32;
        for i in 0..SUBFRAME {
            let exci = exc[i];
            exc[i] = (0.7f32 * exc[i] + 0.3f32 * self.voc_m1) + ((1.0 - 0.85f32 * g) * innov[i] - (0.15f32 * g) * self.voc_m2);
            self.voc_m1 = exci;
            self.voc_m2 = innov[i];
            self.voc_mean = 0.8f32 * self.voc_mean + 0.2f32 * exc[i];
            exc[i] -= self.voc_mean;
        }
    }
}
