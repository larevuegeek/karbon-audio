//! Décodeur CELT (RFC 6716, section 4.3) : en-tête de trame, énergies, allocation, bandes,
//! synthèse (MDCT inverse), post-filtre en peigne et désaccentuation. Sortie flottante à
//! 48 kHz, entrelacée, normalisée sur [-1, 1].
//!
//! Mémoire de synthèse et masquage des pertes organisés comme libopus actuel (la référence
//! des transitions entre modes sans redondance) : bruit mis en forme par les énergies
//! passées, ou prolongation périodique de la hauteur tonale par prédiction linéaire.

use super::opus_celt_bands::{BandScratch, BandsParams, anti_collapse, decode_all_bands, denormalise_bands};
use super::opus_celt_energy::{decode_coarse_energy, decode_energy_finalise, decode_fine_energy};
use super::opus_celt_lpc::{
    LPC_ORDER, PLC_PITCH_LAG_MAX, PLC_PITCH_LAG_MIN, autocorr, fir, iir, lpc_from_autocorr, pitch_downsample,
    pitch_search,
};
use super::opus_celt_mdct::CeltMdct;
use super::opus_celt_pvq::{lcg_rand, renormalise};
use super::opus_celt_rate::{BANDS, compute_allocation, init_caps};
use super::opus_celt_tables::{EBANDS, SPREAD_ICDF, TAPSET_ICDF, TF_SELECT_TABLE, TRIM_ICDF, WINDOW};
use super::opus_range_decoder::{BITRES, OpusRangeDecoder};

const OVERLAP: usize = 120;
const SHORT_MDCT: usize = 120;
const MAX_FRAME: usize = 960;
const DECODE_BUFFER: usize = 2048;
const MAX_PERIOD: usize = 1024;
const COMBFILTER_MIN_PERIOD: i32 = 15;
const PREEMPHASIS: f32 = 0.850_006_1;
/// Ajouté avant la désaccentuation (référence flottante) pour éviter les dénormaux.
const VERY_SMALL: f32 = 1e-30;
const SPREAD_NORMAL: usize = 2;
const COMB_GAINS: [[f32; 3]; 3] =
    [[0.306_640_63, 0.217_041_02, 0.129_638_67], [0.463_867_2, 0.268_066_4, 0.0], [0.799_804_7, 0.100_097_656, 0.0]];

/// Nature de la dernière trame produite (masquage).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameType {
    None,
    Normal,
    PlcNoise,
    PlcPeriodic,
}

/// Données d'une trame CELT.
pub(crate) enum CeltInput<'a, 'b> {
    /// Trame perdue : masquage.
    Lost,
    /// Trame autonome (redondance, trame de silence) : décodeur d'intervalle propre.
    Owned(&'a [u8]),
    /// Suite d'une trame Opus (CELT seul ou hybride) : décodeur partagé et taille en octets.
    Shared(&'a mut OpusRangeDecoder<'b>, usize),
}

pub(crate) struct CeltDecoder {
    channels: usize,
    stream_channels: usize,
    start: usize,
    end: usize,
    disable_inverse: bool,
    rng: u32,
    /// Durée des pertes consécutives (en trames de 2,5 ms).
    loss_duration: i32,
    plc_duration: i32,
    skip_plc: bool,
    last_frame_type: FrameType,
    /// Le masquage périodique a laissé un recouvrement temporel à replier.
    prefilter_and_fold: bool,
    last_pitch_index: usize,
    plc_decay: [f32; 2],
    lpc: [[f32; LPC_ORDER]; 2],
    postfilter_period: i32,
    postfilter_period_old: i32,
    postfilter_gain: f32,
    postfilter_gain_old: f32,
    postfilter_tapset: usize,
    postfilter_tapset_old: usize,
    preemphasis_memory: [f32; 2],
    /// Historique par canal : `DECODE_BUFFER` échantillons puis le recouvrement.
    decode_memory: [Vec<f32>; 2],
    old_band_e: [f32; 2 * BANDS],
    old_log_e: [f32; 2 * BANDS],
    old_log_e2: [f32; 2 * BANDS],
    background_log_e: [f32; 2 * BANDS],
    mdct: CeltMdct,
    freq: Vec<f32>,
    normalized: Vec<f32>,
    bands: BandScratch,
    plc_scratch: Vec<f32>,
}

impl CeltDecoder {
    pub(crate) fn new(channels: usize) -> Self {
        let mut decoder = Self {
            channels,
            stream_channels: channels,
            start: 0,
            end: BANDS,
            disable_inverse: false,
            rng: 0,
            loss_duration: 0,
            plc_duration: 0,
            skip_plc: true,
            last_frame_type: FrameType::None,
            prefilter_and_fold: false,
            last_pitch_index: 0,
            plc_decay: [0.0; 2],
            lpc: [[0.0; LPC_ORDER]; 2],
            postfilter_period: 0,
            postfilter_period_old: 0,
            postfilter_gain: 0.0,
            postfilter_gain_old: 0.0,
            postfilter_tapset: 0,
            postfilter_tapset_old: 0,
            preemphasis_memory: [0.0; 2],
            decode_memory: [vec![0.0; DECODE_BUFFER + OVERLAP], vec![0.0; DECODE_BUFFER + OVERLAP]],
            old_band_e: [0.0; 2 * BANDS],
            old_log_e: [0.0; 2 * BANDS],
            old_log_e2: [0.0; 2 * BANDS],
            background_log_e: [0.0; 2 * BANDS],
            mdct: CeltMdct::new(),
            freq: vec![0.0; 2 * MAX_FRAME],
            normalized: vec![0.0; 2 * MAX_FRAME],
            bands: BandScratch::new(),
            plc_scratch: vec![0.0; PLC_SCRATCH],
        };
        decoder.reset();
        decoder
    }

    /// `OPUS_RESET_STATE`.
    pub(crate) fn reset(&mut self) {
        self.rng = 0;
        self.loss_duration = 0;
        self.plc_duration = 0;
        self.skip_plc = true;
        self.last_frame_type = FrameType::None;
        self.prefilter_and_fold = false;
        self.last_pitch_index = 0;
        self.plc_decay = [0.0; 2];
        self.lpc = [[0.0; LPC_ORDER]; 2];
        self.postfilter_period = 0;
        self.postfilter_period_old = 0;
        self.postfilter_gain = 0.0;
        self.postfilter_gain_old = 0.0;
        self.postfilter_tapset = 0;
        self.postfilter_tapset_old = 0;
        self.preemphasis_memory = [0.0; 2];
        for memory in &mut self.decode_memory {
            memory.fill(0.0);
        }
        self.old_band_e = [0.0; 2 * BANDS];
        self.old_log_e = [-28.0; 2 * BANDS];
        self.old_log_e2 = [-28.0; 2 * BANDS];
        self.background_log_e = [0.0; 2 * BANDS];
    }

    pub(crate) fn set_start_band(&mut self, start: usize) {
        self.start = start.min(BANDS - 1);
    }

    pub(crate) fn set_end_band(&mut self, end: usize) {
        self.end = end.clamp(1, BANDS);
    }

    pub(crate) fn set_stream_channels(&mut self, channels: usize) {
        self.stream_channels = channels.clamp(1, 2);
    }

    /// Inversion de phase de la stéréo d'intensité (RFC 8251, section 10).
    pub(crate) fn set_phase_inversion_disabled(&mut self, disabled: bool) {
        self.disable_inverse = disabled;
    }

    /// Intervalle final du dernier décodage (`OPUS_GET_FINAL_RANGE`).
    pub(crate) fn final_range(&self) -> u32 {
        self.rng
    }

    /// Décode une trame de `frame_size` échantillons (120, 240, 480 ou 960) dans `pcm`
    /// (entrelacé, `channels` canaux). Rend `false` si le paquet est incohérent.
    pub(crate) fn decode(&mut self, input: CeltInput, pcm: &mut [f32], frame_size: usize) -> bool {
        let Some(lm) = (0..4).find(|&lm| SHORT_MDCT << lm == frame_size) else {
            return false;
        };
        let (range, len) = match input {
            CeltInput::Lost => {
                self.decode_lost(pcm, frame_size, lm);
                return true;
            }
            CeltInput::Owned(data) if data.len() > 1 => {
                if data.len() > 1275 {
                    return false;
                }
                let mut range = OpusRangeDecoder::new(data);
                let len = data.len();
                return self.decode_frame(&mut range, len, pcm, frame_size, lm);
            }
            CeltInput::Owned(_) => {
                self.decode_lost(pcm, frame_size, lm);
                return true;
            }
            CeltInput::Shared(range, len) => (range, len),
        };
        if len <= 1 {
            self.decode_lost(pcm, frame_size, lm);
            return true;
        }
        if len > 1275 {
            return false;
        }
        self.decode_frame(range, len, pcm, frame_size, lm)
    }

    fn decode_frame(
        &mut self,
        range: &mut OpusRangeDecoder,
        len: usize,
        pcm: &mut [f32],
        frame_size: usize,
        lm: usize,
    ) -> bool {
        let cc = self.channels;
        let c = self.stream_channels;
        let m = 1usize << lm;
        let n = frame_size;
        let start = self.start;
        let end = self.end;
        let eff_end = end.min(BANDS);

        // Le masquage périodique n'est permis qu'après deux trames reçues de suite.
        if self.loss_duration == 0 {
            self.skip_plc = false;
        }
        if c == 1 {
            for i in 0..BANDS {
                self.old_band_e[i] = self.old_band_e[i].max(self.old_band_e[BANDS + i]);
            }
        }

        let mut total_bits = (len * 8) as i32;
        let mut tell = range.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            range.decode_bit_logp(15)
        } else {
            false
        };
        if silence {
            // Tous les bits restants sont considérés comme lus.
            tell = total_bits;
            range.skip_to(total_bits);
        }

        let mut postfilter_gain = 0.0;
        let mut postfilter_pitch = 0;
        let mut postfilter_tapset = 0;
        if start == 0 && tell + 16 <= total_bits {
            if range.decode_bit_logp(1) {
                let octave = range.decode_uint(6);
                postfilter_pitch = ((16 << octave) + range.decode_bits(4 + octave)) as i32 - 1;
                let qg = range.decode_bits(3);
                if range.tell() + 2 <= total_bits {
                    postfilter_tapset = range.decode_icdf(&TAPSET_ICDF, 2);
                }
                postfilter_gain = 0.09375 * (qg + 1) as f32;
            }
            tell = range.tell();
        }

        let transient = if lm > 0 && tell + 3 <= total_bits {
            let transient = range.decode_bit_logp(3);
            tell = range.tell();
            transient
        } else {
            false
        };
        let short_blocks = transient;
        let intra = tell + 3 <= total_bits && range.decode_bit_logp(3);
        if !intra && self.loss_duration != 0 {
            self.make_energy_prediction_safe(start, end, lm);
        }
        decode_coarse_energy(&mut self.old_band_e, start, end, intra, range, c, lm);

        let mut tf_res = [0i32; BANDS];
        tf_decode(start, end, transient, &mut tf_res, lm, range);

        tell = range.tell();
        let mut spread = SPREAD_NORMAL;
        if tell + 4 <= total_bits {
            spread = range.decode_icdf(&SPREAD_ICDF, 5);
        }

        let mut caps = [0i32; BANDS];
        init_caps(&mut caps, lm, c);
        let mut offsets = [0i32; BANDS];
        let mut dynalloc_logp = 6;
        total_bits <<= BITRES;
        let mut tell_frac = range.tell_frac() as i32;
        for i in start..end {
            let width = (c as i32 * i32::from(EBANDS[i + 1] - EBANDS[i])) << lm;
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut loop_logp = dynalloc_logp;
            let mut boost = 0;
            while tell_frac + (loop_logp << BITRES) < total_bits && boost < caps[i] {
                let flag = range.decode_bit_logp(loop_logp as u32);
                tell_frac = range.tell_frac() as i32;
                if !flag {
                    break;
                }
                boost += quanta;
                total_bits -= quanta;
                loop_logp = 1;
            }
            offsets[i] = boost;
            if boost > 0 {
                dynalloc_logp = 2.max(dynalloc_logp - 1);
            }
        }

        let trim = if tell_frac + (6 << BITRES) <= total_bits { range.decode_icdf(&TRIM_ICDF, 7) as i32 } else { 5 };
        let mut bits = (((len * 8) as i32) << BITRES) - range.tell_frac() as i32 - 1;
        let anti_collapse_reserved =
            if transient && lm >= 2 && bits >= ((lm as i32) + 2) << BITRES { 1 << BITRES } else { 0 };
        bits -= anti_collapse_reserved;
        let allocation = compute_allocation(start, end, &offsets, &caps, trim, bits, c, lm, range);
        decode_fine_energy(&mut self.old_band_e, start, end, &allocation.fine_bits, range, c);

        for memory in &mut self.decode_memory[..cc] {
            memory.copy_within(n..DECODE_BUFFER + OVERLAP, 0);
        }
        let mut collapse_masks = [0u8; 2 * BANDS];
        {
            let (x, y) = self.normalized.split_at_mut(n);
            let x = &mut x[..n];
            x[..m * EBANDS[start] as usize].fill(0.0);
            x[m * EBANDS[eff_end] as usize..].fill(0.0);
            let y = if c == 2 {
                let y = &mut y[..n];
                y[..m * EBANDS[start] as usize].fill(0.0);
                y[m * EBANDS[eff_end] as usize..].fill(0.0);
                Some(y)
            } else {
                None
            };
            let params = BandsParams {
                start,
                end,
                pulses: &allocation.pulses,
                short_blocks,
                spread,
                dual_stereo: allocation.dual_stereo,
                intensity: allocation.intensity,
                tf_res: &tf_res,
                total_bits: ((len * 8) as i32 * (1 << BITRES)) - anti_collapse_reserved,
                balance: allocation.balance,
                lm,
                coded_bands: allocation.coded_bands,
                disable_inverse: self.disable_inverse,
            };
            decode_all_bands(&params, &mut x[..], y, &mut collapse_masks, range, &mut self.rng, &mut self.bands);
        }

        let anti_collapse_on = anti_collapse_reserved > 0 && range.decode_bits(1) != 0;
        let bits_left = (len * 8) as i32 - range.tell();
        decode_energy_finalise(
            &mut self.old_band_e,
            start,
            end,
            &allocation.fine_bits,
            &allocation.fine_priority,
            bits_left,
            range,
            c,
        );
        if anti_collapse_on {
            anti_collapse(
                &mut self.normalized,
                n,
                &collapse_masks,
                lm,
                c,
                start,
                end,
                &self.old_band_e,
                &self.old_log_e,
                &self.old_log_e2,
                &allocation.pulses,
                self.rng,
            );
        }
        if silence {
            self.old_band_e = [-28.0; 2 * BANDS];
        }

        // Synthèse.
        if self.prefilter_and_fold {
            self.prefilter_and_fold(n);
        }
        self.synthesize(c, n, lm, short_blocks, start, eff_end, silence);

        for channel in 0..cc {
            let memory = &mut self.decode_memory[channel];
            self.postfilter_period = self.postfilter_period.max(COMBFILTER_MIN_PERIOD);
            self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MIN_PERIOD);
            let first = DECODE_BUFFER - n;
            comb_filter(
                memory,
                first,
                self.postfilter_period_old,
                self.postfilter_period,
                SHORT_MDCT,
                self.postfilter_gain_old,
                self.postfilter_gain,
                self.postfilter_tapset_old,
                self.postfilter_tapset,
            );
            if lm != 0 {
                comb_filter(
                    memory,
                    first + SHORT_MDCT,
                    self.postfilter_period,
                    postfilter_pitch,
                    n - SHORT_MDCT,
                    self.postfilter_gain,
                    postfilter_gain,
                    self.postfilter_tapset,
                    postfilter_tapset,
                );
            }
        }
        self.postfilter_period_old = self.postfilter_period;
        self.postfilter_gain_old = self.postfilter_gain;
        self.postfilter_tapset_old = self.postfilter_tapset;
        self.postfilter_period = postfilter_pitch;
        self.postfilter_gain = postfilter_gain;
        self.postfilter_tapset = postfilter_tapset;
        if lm != 0 {
            self.postfilter_period_old = self.postfilter_period;
            self.postfilter_gain_old = self.postfilter_gain;
            self.postfilter_tapset_old = self.postfilter_tapset;
        }

        if c == 1 {
            let (first, second) = self.old_band_e.split_at_mut(BANDS);
            second.copy_from_slice(first);
        }
        if !transient {
            self.old_log_e2 = self.old_log_e;
            self.old_log_e = self.old_band_e;
        } else {
            for i in 0..2 * BANDS {
                self.old_log_e[i] = self.old_log_e[i].min(self.old_band_e[i]);
            }
        }
        // Le bruit de fond ne monte que de 2,4 dB/s, sauf après une interruption.
        let increase = 160.min(self.loss_duration + m as i32) as f32 * 0.001;
        for i in 0..2 * BANDS {
            self.background_log_e[i] = (self.background_log_e[i] + increase).min(self.old_band_e[i]);
        }
        for channel in 0..2 {
            for i in (0..start).chain(end..BANDS) {
                self.old_band_e[channel * BANDS + i] = 0.0;
                self.old_log_e[channel * BANDS + i] = -28.0;
                self.old_log_e2[channel * BANDS + i] = -28.0;
            }
        }
        self.rng = range.range();
        self.deemphasis(pcm, n);
        self.loss_duration = 0;
        self.plc_duration = 0;
        self.last_frame_type = FrameType::Normal;
        self.prefilter_and_fold = false;
        range.tell() <= (len * 8) as i32
    }

    /// Synthèse (`celt_synthesis`) : dénormalisation des `c` canaux codés puis MDCT inverse
    /// vers la fin de l'historique de chaque canal de sortie. L'historique doit déjà être
    /// décalé de `n` : la queue brute du bloc précédent précède la zone écrite.
    #[allow(clippy::too_many_arguments)]
    fn synthesize(
        &mut self,
        c: usize,
        n: usize,
        lm: usize,
        short_blocks: bool,
        start: usize,
        end: usize,
        silence: bool,
    ) {
        let m = 1usize << lm;
        let (blocks, sub, shift) = if short_blocks { (m, SHORT_MDCT, 3) } else { (1, n, 3 - lm) };
        let cc = self.channels;
        let first = DECODE_BUFFER - n;
        let freq = &mut self.freq[..n];
        if cc == 1 && c == 2 {
            // Repli en mono des deux canaux codés.
            let (left, right) = self.normalized.split_at(n);
            denormalise_bands(&left[..n], freq, &self.old_band_e[..BANDS], start, end, m, silence);
            let freq2 = &mut self.plc_scratch[..n];
            denormalise_bands(&right[..n], freq2, &self.old_band_e[BANDS..], start, end, m, silence);
            for (a, &b) in freq.iter_mut().zip(freq2.iter()) {
                *a = 0.5 * *a + 0.5 * b;
            }
        }
        for channel in 0..cc {
            if cc == c || (channel == 0 && c == 1) {
                denormalise_bands(
                    &self.normalized[channel * n..(channel + 1) * n],
                    freq,
                    &self.old_band_e[channel * BANDS..],
                    start,
                    end,
                    m,
                    silence,
                );
            }
            let memory = &mut self.decode_memory[channel];
            for block in 0..blocks {
                let output = &mut memory[first + sub * block..first + sub * block + sub + OVERLAP / 2];
                self.mdct.backward(&freq[block..], output, &WINDOW, shift, blocks);
            }
        }
    }

    /// Replie le recouvrement temporel laissé par un masquage périodique pour qu'il se
    /// fonde dans la MDCT de la trame reçue (pré-filtre inverse puis TDAC simulé).
    fn prefilter_and_fold(&mut self, n: usize) {
        let mut etmp = [0f32; OVERLAP];
        for channel in 0..self.channels {
            let memory = &mut self.decode_memory[channel];
            let first = DECODE_BUFFER - n;
            comb_filter_into(
                memory,
                first,
                &mut etmp,
                self.postfilter_period,
                -self.postfilter_gain,
                self.postfilter_tapset,
            );
            for i in 0..OVERLAP / 2 {
                memory[first + i] = WINDOW[i] * etmp[OVERLAP - 1 - i] + WINDOW[OVERLAP - i - 1] * etmp[i];
            }
        }
    }

    /// Après une perte, rend la prédiction d'énergie prudente (pas de remontée brutale).
    fn make_energy_prediction_safe(&mut self, start: usize, end: usize, lm: usize) {
        let missing = 10.min(self.loss_duration >> lm);
        let safety = match lm {
            0 => 1.5,
            1 => 0.5,
            _ => 0.0,
        };
        for channel in 0..2 {
            for i in start..end {
                let index = channel * BANDS + i;
                let e0 = self.old_band_e[index];
                let e1 = self.old_log_e[index];
                let e2 = self.old_log_e2[index];
                if e0 < e1.max(e2) {
                    // L'énergie baissait déjà : la tendance continue.
                    let slope = (e1 - e0).max(0.5 * (e2 - e0));
                    let e0 = e0 - (0f32).max((1 + missing) as f32 * slope);
                    self.old_band_e[index] = (-20.0f32).max(e0);
                } else {
                    self.old_band_e[index] = e0.min(e1).min(e2);
                }
                self.old_band_e[index] -= safety;
            }
        }
    }

    fn deemphasis(&mut self, pcm: &mut [f32], n: usize) {
        let channels = self.channels;
        for channel in 0..channels {
            let memory = &self.decode_memory[channel][DECODE_BUFFER - n..DECODE_BUFFER];
            let mut m = self.preemphasis_memory[channel];
            for (j, &x) in memory.iter().enumerate() {
                let tmp = x + VERY_SMALL + m;
                m = PREEMPHASIS * tmp;
                pcm[j * channels + channel] = tmp * (1.0 / 32768.0);
            }
            self.preemphasis_memory[channel] = m;
        }
    }

    /// Masquage d'une trame perdue (`celt_decode_lost` de libopus, sans réseau neuronal) :
    /// bruit mis en forme par les énergies (bande de départ non nulle, pertes longues ou
    /// première perte après une réinitialisation), sinon prolongation périodique.
    fn decode_lost(&mut self, pcm: &mut [f32], n: usize, lm: usize) {
        let start = self.start;
        let frame_type = if self.plc_duration >= 40 || start != 0 || self.skip_plc {
            FrameType::PlcNoise
        } else {
            FrameType::PlcPeriodic
        };
        if frame_type == FrameType::PlcNoise {
            self.conceal_noise(n, lm);
        } else {
            self.conceal_periodic(n);
        }
        self.loss_duration = 10000.min(self.loss_duration + (1 << lm));
        self.plc_duration = 10000.min(self.plc_duration + (1 << lm));
        self.last_frame_type = frame_type;
        self.deemphasis(pcm, n);
    }

    fn conceal_noise(&mut self, n: usize, lm: usize) {
        let channels = self.channels;
        let m = 1usize << lm;
        let start = self.start;
        let end = self.end;
        let eff_end = start.max(end.min(BANDS));
        for memory in &mut self.decode_memory[..channels] {
            memory.copy_within(n..DECODE_BUFFER + OVERLAP, 0);
        }
        if self.prefilter_and_fold {
            self.prefilter_and_fold(n);
        }
        let mut decay = m as f32 * 0.0625;
        if self.last_frame_type != FrameType::PlcNoise {
            decay += 1f32.max(160.min(self.loss_duration) as f32 * 0.0625);
        }
        for channel in 0..channels {
            for i in start..end {
                let index = channel * BANDS + i;
                self.old_band_e[index] = self.background_log_e[index].max(self.old_band_e[index] - decay);
            }
        }
        let mut seed = self.rng;
        for channel in 0..channels {
            let x = &mut self.normalized[channel * n..(channel + 1) * n];
            for i in start..eff_end {
                let band = m * EBANDS[i] as usize..m * EBANDS[i + 1] as usize;
                for value in &mut x[band.clone()] {
                    seed = lcg_rand(seed);
                    *value = ((seed as i32) >> 20) as f32;
                }
                renormalise(&mut x[band], 1.0);
            }
        }
        self.rng = seed;
        self.synthesize(channels, n, lm, false, start, eff_end, false);
        // Post-filtre avec les derniers paramètres.
        self.postfilter_period = self.postfilter_period.max(COMBFILTER_MIN_PERIOD);
        self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MIN_PERIOD);
        for channel in 0..channels {
            let memory = &mut self.decode_memory[channel];
            let first = DECODE_BUFFER - n;
            comb_filter(
                memory,
                first,
                self.postfilter_period_old,
                self.postfilter_period,
                SHORT_MDCT,
                self.postfilter_gain_old,
                self.postfilter_gain,
                self.postfilter_tapset_old,
                self.postfilter_tapset,
            );
            if lm != 0 {
                comb_filter(
                    memory,
                    first + SHORT_MDCT,
                    self.postfilter_period,
                    self.postfilter_period,
                    n - SHORT_MDCT,
                    self.postfilter_gain,
                    self.postfilter_gain,
                    self.postfilter_tapset,
                    self.postfilter_tapset,
                );
            }
        }
        self.postfilter_period_old = self.postfilter_period;
        self.postfilter_gain_old = self.postfilter_gain;
        self.postfilter_tapset_old = self.postfilter_tapset;
        self.prefilter_and_fold = false;
        // Pas de masquage périodique avant deux trames reçues de suite.
        self.skip_plc = true;
    }

    /// Prolongation périodique : excitation LPC répétée à la période tonale, atténuée,
    /// resynthétisée puis raccordée à la trame précédente.
    fn conceal_periodic(&mut self, n: usize) {
        let channels = self.channels;
        let first_loss = self.last_frame_type != FrameType::PlcPeriodic;
        let mut fade = 1f32;
        if first_loss {
            self.last_pitch_index = self.plc_pitch_search();
        } else if self.plc_duration * SHORT_MDCT as i32 >= self.last_pitch_index as i32 {
            fade = 0.8;
        }
        let pitch = self.last_pitch_index.max(1);
        let exc_length = MAX_PERIOD.max(2 * pitch);
        let extrapolation_len = n + OVERLAP;
        let (signal, rest) = self.plc_scratch.split_at_mut(2 * MAX_PERIOD + LPC_ORDER);
        let (exc, rest) = rest.split_at_mut(2 * MAX_PERIOD);
        let (filter_scratch, _) = rest.split_at_mut(2 * MAX_PERIOD);
        let signal = &mut signal[..exc_length + LPC_ORDER];
        let exc = &mut exc[..exc_length];
        for channel in 0..channels {
            let buf = &mut self.decode_memory[channel];
            signal.copy_from_slice(&buf[DECODE_BUFFER - exc_length - LPC_ORDER..DECODE_BUFFER]);
            let lpc = &mut self.lpc[channel];
            if first_loss {
                // LPC des `MAX_PERIOD` derniers échantillons avant la perte.
                let mut ac = [0f32; LPC_ORDER + 1];
                autocorr(&signal[LPC_ORDER + exc_length - MAX_PERIOD..], &mut ac, &WINDOW, LPC_ORDER, filter_scratch);
                ac[0] *= 1.0001;
                for (i, value) in ac.iter_mut().enumerate().skip(1) {
                    *value -= *value * (0.008f32 * 0.008f32) * i as f32 * i as f32;
                }
                lpc_from_autocorr(lpc, &ac);
            }
            fir(signal, lpc, exc);
            let decay;
            if first_loss {
                let mut e1 = 1f32;
                let mut e2 = 1f32;
                for i in 0..pitch {
                    let e = exc[exc_length - pitch + i];
                    e1 += e * e;
                    let e = exc[exc_length - 2 * pitch + i];
                    e2 += e * e;
                }
                e1 = e1.min(e2);
                decay = (f64::from(e1 / e2)).sqrt() as f32;
                self.plc_decay[channel] = decay;
            } else {
                decay = self.plc_decay[channel];
            }
            // Multiple entier de la période, tant que l'énergie varie de moins de 6 dB.
            let mut period = pitch;
            {
                let k_max = exc_length / pitch;
                let mut e0 = 1f32;
                for i in 0..pitch {
                    let e = exc[exc_length - pitch + i];
                    e0 += e * e;
                }
                let mut k = 2;
                while k <= k_max {
                    let mut ek = 1f32;
                    for i in 0..pitch {
                        let e = exc[exc_length - k * pitch + i];
                        ek += e * e;
                    }
                    if ek < 0.25 * e0 || e0 < 0.25 * ek {
                        break;
                    }
                    k += 1;
                }
                period *= k - 1;
            }
            let mut old_overlap = [0f32; OVERLAP / 2];
            if self.last_frame_type == FrameType::Normal {
                old_overlap.copy_from_slice(&buf[DECODE_BUFFER..DECODE_BUFFER + OVERLAP / 2]);
            }
            buf.copy_within(n..DECODE_BUFFER, 0);
            let offset = exc_length - period;
            let mut attenuation = fade * decay;
            let mut s1 = 0f32;
            let mut j = 0;
            let out = DECODE_BUFFER - n;
            for i in 0..extrapolation_len {
                if j >= period {
                    j -= period;
                    attenuation *= decay;
                }
                buf[out + i] = attenuation * exc[offset + j];
                let tmp = attenuation * signal[LPC_ORDER + offset + j];
                s1 += tmp * tmp;
                j += 1;
            }
            let mut lpc_mem = [0f32; LPC_ORDER];
            for (i, value) in lpc_mem.iter_mut().enumerate() {
                *value = buf[out - 1 - i];
            }
            iir(&mut buf[out..out + extrapolation_len], lpc, &mut lpc_mem, filter_scratch);
            // Atténuation si la synthèse dépasse l'énergie attendue (ou explose).
            let mut s2 = 0f32;
            for &value in &buf[out..out + extrapolation_len] {
                s2 += value * value;
            }
            if !(s1 > 0.2 * s2) {
                buf[out..out + extrapolation_len].fill(0.0);
            } else if s1 < s2 {
                let ratio = (f64::from((s1 + 1.0) / (s2 + 1.0))).sqrt() as f32;
                for i in 0..OVERLAP {
                    let gain = 1.0 - WINDOW[i] * (1.0 - ratio);
                    buf[out + i] *= gain;
                }
                for value in &mut buf[out + OVERLAP..out + extrapolation_len] {
                    *value *= ratio;
                }
            }
            if self.last_frame_type == FrameType::Normal {
                // Raccord TDAC avec la queue brute de la dernière trame reçue.
                let mut etmp = [0f32; OVERLAP];
                comb_filter_into(
                    buf,
                    out,
                    &mut etmp,
                    self.postfilter_period_old,
                    -self.postfilter_gain_old,
                    self.postfilter_tapset_old,
                );
                for i in 0..OVERLAP / 2 {
                    let w1 = WINDOW[i];
                    let w2 = WINDOW[OVERLAP - 1 - i];
                    let x2 = old_overlap[i];
                    let x1 = w2 * etmp[OVERLAP - 1 - i] - w1 * etmp[i];
                    buf[out + i] = w2 * x2 - w1 * x1;
                    buf[out + OVERLAP - 1 - i] = w1 * x2 + w2 * x1;
                }
                comb_filter(
                    buf,
                    out,
                    self.postfilter_period_old,
                    self.postfilter_period_old,
                    OVERLAP,
                    self.postfilter_gain_old,
                    self.postfilter_gain_old,
                    self.postfilter_tapset_old,
                    self.postfilter_tapset_old,
                );
            }
        }
        self.prefilter_and_fold = true;
    }

    /// Période tonale (`celt_plc_pitch_search`) sur l'historique décimé par 2.
    fn plc_pitch_search(&mut self) -> usize {
        let (lp, rest) = self.plc_scratch.split_at_mut(DECODE_BUFFER / 2);
        let channels: [&[f32]; 2] = [&self.decode_memory[0], &self.decode_memory[1]];
        pitch_downsample(&channels[..self.channels], lp, rest);
        let index = pitch_search(
            &lp[PLC_PITCH_LAG_MAX / 2..],
            lp,
            DECODE_BUFFER - PLC_PITCH_LAG_MAX,
            PLC_PITCH_LAG_MAX - PLC_PITCH_LAG_MIN,
            rest,
        );
        PLC_PITCH_LAG_MAX.saturating_sub(index).max(1)
    }
}

/// Tampon de travail du masquage : signal, excitation et filtres.
const PLC_SCRATCH: usize = 6 * MAX_PERIOD + LPC_ORDER;

fn tf_decode(
    start: usize,
    end: usize,
    transient: bool,
    tf_res: &mut [i32; BANDS],
    lm: usize,
    range: &mut OpusRangeDecoder,
) {
    let mut budget = range.storage() as u32 * 8;
    let mut tell = range.tell() as u32;
    let mut logp = if transient { 2 } else { 4 };
    let select_reserved = lm > 0 && tell + logp + 1 <= budget;
    budget -= u32::from(select_reserved);
    let mut changed = 0;
    let mut current = 0;
    for value in tf_res.iter_mut().take(end).skip(start) {
        if tell + logp <= budget {
            current ^= i32::from(range.decode_bit_logp(logp));
            tell = range.tell() as u32;
            changed |= current;
        }
        *value = current;
        logp = if transient { 4 } else { 5 };
    }
    let base = lm * 8 + 4 * usize::from(transient);
    let mut select = 0;
    if select_reserved && TF_SELECT_TABLE[base + changed as usize] != TF_SELECT_TABLE[base + 2 + changed as usize] {
        select = usize::from(range.decode_bit_logp(1));
    }
    for value in tf_res.iter_mut().take(end).skip(start) {
        *value = i32::from(TF_SELECT_TABLE[base + 2 * select + *value as usize]);
    }
}

/// Post-filtre en peigne, en place sur `memory[first..first + n]` (l'historique précède).
/// Le recouvrement fond les anciens paramètres (T0, g0) dans les nouveaux (T1, g1).
#[allow(clippy::too_many_arguments)]
fn comb_filter(
    memory: &mut [f32],
    first: usize,
    t0: i32,
    t1: i32,
    n: usize,
    g0: f32,
    g1: f32,
    tapset0: usize,
    tapset1: usize,
) {
    if g0 == 0.0 && g1 == 0.0 {
        return;
    }
    let t0 = t0.max(COMBFILTER_MIN_PERIOD) as usize;
    let t1 = t1.max(COMBFILTER_MIN_PERIOD) as usize;
    let g00 = g0 * COMB_GAINS[tapset0][0];
    let g01 = g0 * COMB_GAINS[tapset0][1];
    let g02 = g0 * COMB_GAINS[tapset0][2];
    let g10 = g1 * COMB_GAINS[tapset1][0];
    let g11 = g1 * COMB_GAINS[tapset1][1];
    let g12 = g1 * COMB_GAINS[tapset1][2];
    let mut x1 = memory[first + 1 - t1];
    let mut x2 = memory[first - t1];
    let mut x3 = memory[first - t1 - 1];
    let mut x4 = memory[first - t1 - 2];
    let overlap = if g0 == g1 && t0 == t1 && tapset0 == tapset1 { 0 } else { OVERLAP.min(n) };
    for i in 0..overlap {
        let p = first + i;
        let x0 = memory[p + 2 - t1];
        let f = WINDOW[i] * WINDOW[i];
        memory[p] = memory[p]
            + ((1.0 - f) * g00) * memory[p - t0]
            + ((1.0 - f) * g01) * (memory[p + 1 - t0] + memory[p - t0 - 1])
            + ((1.0 - f) * g02) * (memory[p + 2 - t0] + memory[p - t0 - 2])
            + (f * g10) * x2
            + (f * g11) * (x1 + x3)
            + (f * g12) * (x0 + x4);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
    if g1 == 0.0 {
        return;
    }
    let first = first + overlap;
    let mut x4 = memory[first - t1 - 2];
    let mut x3 = memory[first - t1 - 1];
    let mut x2 = memory[first - t1];
    let mut x1 = memory[first + 1 - t1];
    for p in first..first + n - overlap {
        let x0 = memory[p + 2 - t1];
        memory[p] = memory[p] + g10 * x2 + g11 * (x1 + x3) + g12 * (x0 + x4);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
}

/// Filtre en peigne constant (période `t`, gain `g`) de `memory[first..]` vers `out`, sans
/// modifier l'entrée ; simple copie si le gain est nul.
fn comb_filter_into(memory: &[f32], first: usize, out: &mut [f32], t: i32, g: f32, tapset: usize) {
    if g == 0.0 {
        out.copy_from_slice(&memory[first..first + out.len()]);
        return;
    }
    let t = t.max(COMBFILTER_MIN_PERIOD) as usize;
    let g10 = g * COMB_GAINS[tapset][0];
    let g11 = g * COMB_GAINS[tapset][1];
    let g12 = g * COMB_GAINS[tapset][2];
    let mut x4 = memory[first - t - 2];
    let mut x3 = memory[first - t - 1];
    let mut x2 = memory[first - t];
    let mut x1 = memory[first + 1 - t];
    for (i, value) in out.iter_mut().enumerate() {
        let p = first + i;
        let x0 = memory[p + 2 - t];
        *value = memory[p] + g10 * x2 + g11 * (x1 + x3) + g12 * (x0 + x4);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
}

#[cfg(test)]
#[path = "opus_celt_decoder_tests.rs"]
mod tests;
