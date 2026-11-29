//! Modes larges de Speex par sous-bandes : la bande basse (bande étroite, ou large bande pour
//! l'ultra-large) puis une bande haute LPC d'ordre 8, réunies par un filtre QMF. Sans
//! innovation transmise, la bande haute replie celle de la bande basse. Portage de
//! `sb_decode` de libspeex.

use super::speex_bits::SpeexBits;
use super::speex_dsp::{compute_rms, iir_mem16, qmf_synth, speex_rand};
use super::speex_lsp::{lsp_interpolate, lsp_to_lpc, lsp_unquant};
use super::speex_modes::{HIGH_SUBMODES, innovation_unquant};
use super::speex_narrowband::{Frame, NarrowbandDecoder};
use crate::decoder::invalid_data;
use std::io;

const ORDER: usize = 8;
const SUBFRAMES: usize = 4;
const QMF_ORDER: usize = 64;
const LSP_MARGIN: f32 = 0.05;

const GC_QUANT_BOUND: [f32; 16] = [
    0.97979, 1.28384, 1.68223, 2.20426, 2.88829, 3.78458, 4.95900, 6.49787, 8.51428, 11.15642, 14.61846, 19.15484, 25.09895,
    32.88761, 43.09325, 56.46588,
];

/// Filtre QMF de 64 coefficients.
const H0: [f32; QMF_ORDER] = [
    3.596189e-05, -0.0001123515, -0.0001104587, 0.0002790277, 0.0002298438, -0.0005953563, -0.0003823631, 0.00113826,
    0.0005308539, -0.001986177, -0.0006243724, 0.003235877, 0.0005743159, -0.004989147, -0.0002584767, 0.007367171,
    -0.0004857935, -0.01050689, 0.001894714, 0.01459396, -0.004313674, -0.01994365, 0.00828756, 0.02716055, -0.01485397,
    -0.03764973, 0.026447, 0.05543245, -0.05095487, -0.09779096, 0.1382363, 0.4600981, 0.4600981, 0.1382363, -0.09779096,
    -0.05095487, 0.05543245, 0.026447, -0.03764973, -0.01485397, 0.02716055, 0.00828756, -0.01994365, -0.004313674,
    0.01459396, 0.001894714, -0.01050689, -0.0004857935, 0.007367171, -0.0002584767, -0.004989147, 0.0005743159,
    0.003235877, -0.0006243724, -0.001986177, 0.0005308539, 0.00113826, -0.0003823631, -0.0005953563, 0.0002298438,
    0.0002790277, -0.0001104587, -0.0001123515, 3.596189e-05,
];

pub(super) enum LowBand {
    Narrow(Box<NarrowbandDecoder>),
    Wide(Box<WidebandDecoder>),
}

impl LowBand {
    fn decode(&mut self, bits: &mut SpeexBits, out: &mut [f32], innovation: &mut [f32]) -> io::Result<Frame> {
        match self {
            Self::Narrow(decoder) => decoder.decode(bits, out, innovation),
            Self::Wide(decoder) => decoder.decode(bits, out, Some(innovation)),
        }
    }

    fn pi_gain(&self) -> [f32; SUBFRAMES] {
        match self {
            Self::Narrow(decoder) => decoder.pi_gain(),
            Self::Wide(decoder) => decoder.pi_gain,
        }
    }

    fn exc_rms(&self) -> [f32; SUBFRAMES] {
        match self {
            Self::Narrow(decoder) => decoder.exc_rms(),
            Self::Wide(decoder) => decoder.exc_rms,
        }
    }

    pub(super) fn narrowband(&mut self) -> &mut NarrowbandDecoder {
        match self {
            Self::Narrow(decoder) => decoder,
            Self::Wide(decoder) => decoder.low.narrowband(),
        }
    }
}

pub(super) struct WidebandDecoder {
    low: LowBand,
    /// Échantillons par bande et par trame (160 en large bande, 320 en ultra-large).
    frame: usize,
    subframe: usize,
    folding_gain: f32,
    submodes: &'static [Option<super::speex_modes::Submode>],
    first: bool,
    g0_mem: [f32; QMF_ORDER],
    g1_mem: [f32; QMF_ORDER],
    exc_buf: Vec<f32>,
    old_qlsp: [f32; ORDER],
    interp_qlpc: [f32; ORDER],
    mem_sp: [f32; ORDER],
    pi_gain: [f32; SUBFRAMES],
    exc_rms: [f32; SUBFRAMES],
    last_ener: f32,
    seed: u32,
}

impl WidebandDecoder {
    /// Large bande (16 kHz).
    pub(super) fn wideband() -> Self {
        Self::new(LowBand::Narrow(Box::new(NarrowbandDecoder::new(true))), 160, 0.9, &HIGH_SUBMODES)
    }

    /// Ultra-large bande (32 kHz) : seul le repli est défini pour la bande haute.
    pub(super) fn ultra_wideband() -> Self {
        Self::new(LowBand::Wide(Box::new(Self::wideband())), 320, 0.7, &HIGH_SUBMODES[..2])
    }

    fn new(low: LowBand, frame: usize, folding_gain: f32, submodes: &'static [Option<super::speex_modes::Submode>]) -> Self {
        let subframe = frame / SUBFRAMES;
        Self {
            low,
            frame,
            subframe,
            folding_gain,
            submodes,
            first: true,
            g0_mem: [0.0; QMF_ORDER],
            g1_mem: [0.0; QMF_ORDER],
            exc_buf: vec![0.0; subframe],
            old_qlsp: [0.0; ORDER],
            interp_qlpc: [0.0; ORDER],
            mem_sp: [0.0; ORDER],
            pi_gain: [0.0; SUBFRAMES],
            exc_rms: [0.0; SUBFRAMES],
            last_ener: 0.0,
            seed: 1000,
        }
    }

    pub(super) fn narrowband(&mut self) -> &mut NarrowbandDecoder {
        self.low.narrowband()
    }

    fn dtx(&self) -> bool {
        match &self.low {
            LowBand::Narrow(decoder) => decoder.dtx(),
            LowBand::Wide(decoder) => decoder.dtx(),
        }
    }

    /// Bande haute de synthèse puis recombinaison QMF de `out` (deux bandes de `frame`).
    fn synthesize(&mut self, out: &mut [f32]) {
        let frame = self.frame;
        let (low, high) = out[..2 * frame].split_at_mut(frame);
        iir_mem16(None, high, &self.interp_qlpc, &mut self.mem_sp);
        let (low, high) = (low.to_vec(), high.to_vec());
        qmf_synth(&low, &high, &H0, &mut out[..2 * frame], &mut self.g0_mem, &mut self.g1_mem);
    }

    /// Décode une trame (`2 × frame` échantillons dans `out`) ; `innovation`, quand cette
    /// couche est la bande basse d'une autre, reçoit l'excitation de la bande haute un
    /// échantillon sur deux.
    pub(super) fn decode(&mut self, bits: &mut SpeexBits, out: &mut [f32], mut innovation: Option<&mut [f32]>) -> io::Result<Frame> {
        let frame = self.frame;
        let subframe = self.subframe;
        {
            let (low_out, low_innovation) = out[..2 * frame].split_at_mut(frame);
            if self.low.decode(bits, low_out, low_innovation)? == Frame::End {
                return Ok(Frame::End);
            }
        }
        let dtx = self.dtx();
        let mode = if bits.remaining() > 0 && bits.peek() != 0 {
            bits.unpack(1);
            bits.unpack(3) as usize
        } else {
            0
        };
        let submode = match self.submodes.get(mode) {
            Some(submode) => *submode,
            None => return Err(invalid_data("Mode Speex invalide")),
        };
        let Some(submode) = submode else {
            if mode != 0 {
                return Err(invalid_data("Mode Speex invalide"));
            }
            self.first = true;
            if dtx {
                // Transmission discontinue : bruit à l'énergie de la dernière trame.
                for value in &mut out[frame..2 * frame] {
                    *value = speex_rand(self.last_ener, &mut self.seed);
                }
            } else {
                out[frame..2 * frame].fill(1e-15);
            }
            self.synthesize(out);
            return Ok(Frame::Decoded);
        };

        let low_pi_gain = self.low.pi_gain();
        let low_exc_rms = self.low.exc_rms();
        let mut qlsp = [0f32; ORDER];
        lsp_unquant(submode.lsp, &mut qlsp, bits);
        if self.first {
            self.old_qlsp = qlsp;
        }
        let mut interp_qlsp = [0f32; ORDER];
        let mut ak = [0f32; ORDER];
        let mut exc = vec![0f32; subframe];
        let mut exc_ener_sum = 0f32;
        for sub in 0..SUBFRAMES {
            let offset = subframe * sub;
            if let Some(innovation) = innovation.as_deref_mut() {
                innovation[2 * offset..2 * (offset + subframe)].fill(0.0);
            }
            lsp_interpolate(&self.old_qlsp, &qlsp, &mut interp_qlsp, sub, SUBFRAMES, LSP_MARGIN);
            lsp_to_lpc(&interp_qlsp, &mut ak);
            // Réponses des filtres basse et haute à 4 kHz (milieu de la bande).
            let mut pi_gain = 1f32;
            let mut rh = 1f32;
            for i in (0..ORDER).step_by(2) {
                rh += ak[i + 1] - ak[i];
                pi_gain += ak[i] + ak[i + 1];
            }
            self.pi_gain[sub] = pi_gain;
            let rl = low_pi_gain[sub];
            let filter_ratio = ((f64::from(rl) + 0.01) / (f64::from(rh) + 0.01)) as f32;

            exc.fill(0.0);
            match submode.innovation {
                None => {
                    // Repli : innovation de la bande basse, signe alterné.
                    let quant = bits.unpack(5) as i32;
                    let g = f64::from(0.125f32 * (quant - 10) as f32).exp() as f32;
                    let g = g / filter_ratio;
                    let folded = &out[frame + offset..frame + offset + subframe];
                    for i in (0..subframe).step_by(2) {
                        exc[i] = self.folding_gain * folded[i] * g;
                        exc[i + 1] = -(self.folding_gain * folded[i + 1] * g);
                    }
                }
                Some(model) => {
                    let quant = bits.unpack(4) as usize;
                    let el = low_exc_rms[sub];
                    let mut gc = (0.87360 * f64::from(GC_QUANT_BOUND[quant])) as f32;
                    if subframe == 80 {
                        // Approximation de √2 écrite dans libspeex.
                        #[allow(clippy::approx_constant)]
                        let sqrt2 = 1.4142f32;
                        gc *= sqrt2;
                    }
                    let scale = gc * el / filter_ratio;
                    innovation_unquant(model, &mut exc, bits, &mut self.seed);
                    for value in &mut exc {
                        *value *= scale;
                    }
                    if submode.double_codebook {
                        let mut innov2 = vec![0f32; subframe];
                        innovation_unquant(model, &mut innov2, bits, &mut self.seed);
                        let scale = 0.4f32 * scale;
                        for (value, extra) in exc.iter_mut().zip(innov2) {
                            *value += scale * extra;
                        }
                    }
                }
            }
            if let Some(innovation) = innovation.as_deref_mut() {
                for i in 0..subframe {
                    innovation[2 * (offset + i)] = exc[i];
                }
            }
            iir_mem16(Some(&self.exc_buf), &mut out[frame + offset..frame + offset + subframe], &self.interp_qlpc, &mut self.mem_sp);
            self.exc_buf.copy_from_slice(&exc);
            self.interp_qlpc = ak;
            self.exc_rms[sub] = compute_rms(&self.exc_buf);
            exc_ener_sum += self.exc_rms[sub] * self.exc_rms[sub] / SUBFRAMES as f32;
        }
        self.last_ener = f64::from(exc_ener_sum).sqrt() as f32;
        let (low, high) = (out[..frame].to_vec(), out[frame..2 * frame].to_vec());
        qmf_synth(&low, &high, &H0, &mut out[..2 * frame], &mut self.g0_mem, &mut self.g1_mem);
        self.old_qlsp = qlsp;
        self.first = false;
        Ok(Frame::Decoded)
    }
}
