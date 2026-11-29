//! Décodeur WMA Voice (format 0x000A) : codec de parole CELP à 8 ou 16 kHz.
//!
//! Un paquet (`block_align` octets) porte un en-tête (nombre de super-trames, bits débordant
//! du paquet précédent) puis des super-trames de 480 échantillons, la dernière pouvant finir
//! dans le paquet suivant. Une super-trame contient trois trames de 160 échantillons :
//! LSP (indépendantes ou résiduelles), type de trame (VLC), excitation adaptative (hauteur
//! par trame ou par bloc) et fixe (impulsions ou dictionnaire), filtre de synthèse LPC, puis
//! le post-filtre facultatif (lissage de Kalman, débruitage de Wiener, gain adaptatif, filtre
//! de composante continue).
//!
//! Le comportement de référence est celui du décodeur de FFmpeg (aucune spécification
//! publique) : chaque appel de la référence est reproduit sur le paquet, y compris les
//! transformées de longueur impaire du post-filtre et leurs particularités numériques.

use super::wma_voice_tables::*;
use super::wma_voice_transforms::Transforms;
use crate::decoder::{
    AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data, unsupported,
};
use crate::source::format::asf::AsfAudioStream;
use std::f64::consts::PI;
use std::io;

const MAX_LSPS: usize = 16;
const MAX_FRAMESIZE: usize = 160;
const MAX_SIGNAL_HISTORY: usize = 416;
const MAX_SFRAMESIZE: usize = MAX_FRAMESIZE * 3;
/// Octets du tampon des super-trames à cheval sur deux paquets.
const SFRAME_CACHE_MAXSIZE: usize = 256;
/// Marge avant l'historique d'excitation (lectures de l'interpolation).
const EXC_PAD: usize = 16;

const ACB_NONE: u8 = 0;
const ACB_ASYMMETRIC: u8 = 1;
const ACB_HAMMING: u8 = 2;
const FCB_SILENCE: u8 = 0;
const FCB_HARDCODED: u8 = 1;
const FCB_AW_PULSES: u8 = 2;
const FCB_EXC_PULSES: u8 = 3;

/// Type de trame : blocs, log2(blocs), dictionnaire adaptatif, fixe, paires d'impulsions.
#[derive(Clone, Copy)]
struct FrameDesc {
    n_blocks: u8,
    log_n_blocks: u8,
    acb_type: u8,
    fcb_type: u8,
    dbl_pulses: u8,
}

const fn desc(n_blocks: u8, log_n_blocks: u8, acb_type: u8, fcb_type: u8, dbl_pulses: u8) -> FrameDesc {
    FrameDesc {
        n_blocks,
        log_n_blocks,
        acb_type,
        fcb_type,
        dbl_pulses,
    }
}

const FRAME_DESCS: [FrameDesc; 17] = [
    desc(1, 0, ACB_NONE, FCB_SILENCE, 0),
    desc(2, 1, ACB_NONE, FCB_HARDCODED, 0),
    desc(2, 1, ACB_ASYMMETRIC, FCB_AW_PULSES, 0),
    desc(2, 1, ACB_ASYMMETRIC, FCB_EXC_PULSES, 2),
    desc(2, 1, ACB_ASYMMETRIC, FCB_EXC_PULSES, 5),
    desc(4, 2, ACB_ASYMMETRIC, FCB_EXC_PULSES, 0),
    desc(4, 2, ACB_ASYMMETRIC, FCB_EXC_PULSES, 2),
    desc(4, 2, ACB_ASYMMETRIC, FCB_EXC_PULSES, 5),
    desc(2, 1, ACB_HAMMING, FCB_EXC_PULSES, 0),
    desc(2, 1, ACB_HAMMING, FCB_EXC_PULSES, 2),
    desc(2, 1, ACB_HAMMING, FCB_EXC_PULSES, 5),
    desc(4, 2, ACB_HAMMING, FCB_EXC_PULSES, 0),
    desc(4, 2, ACB_HAMMING, FCB_EXC_PULSES, 2),
    desc(4, 2, ACB_HAMMING, FCB_EXC_PULSES, 5),
    desc(8, 3, ACB_HAMMING, FCB_EXC_PULSES, 0),
    desc(8, 3, ACB_HAMMING, FCB_EXC_PULSES, 2),
    desc(8, 3, ACB_HAMMING, FCB_EXC_PULSES, 5),
];

/// Position de départ des impulsions à fenêtre adaptative.
const AW_START_OFFSET: [i32; 94] = [
    -11, -9, -7, -5, -3, -1, 1, 3, 5, 7, 9, 11, 13, 15, 18, 17, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 35, 37, 39, 41, 43, 45, 47, 49, 51, 53, 55, 57, 59, 61, 63, 65,
    67, 69, 71, 73, 75, 77, 79, 81, 83, 85, 87, 89, 91, 93, 95, 97, 99, 101, 103, 105, 107, 109,
    111, 113, 115, 117, 119, 121, 123, 125, 127, 129, 131, 133, 135, 137, 139, 141, 143, 145, 147,
    149, 151, 153, 155, 157, 159,
];

/// Lecteur de bits MSB-first à la manière de la référence : au-delà de la taille annoncée, les
/// lectures rendent des zéros et le reste devient négatif.
struct Bits<'a> {
    data: &'a [u8],
    position: usize,
    size: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], size: usize) -> Self {
        Self {
            data,
            position: 0,
            size,
        }
    }

    fn left(&self) -> i64 {
        self.size as i64 - self.position as i64
    }

    fn bit_at(&self, position: usize) -> u32 {
        if position >= self.size {
            return 0;
        }
        self.data
            .get(position >> 3)
            .map_or(0, |byte| u32::from(byte >> (7 - (position & 7)) & 1))
    }

    fn read(&mut self, count: u32) -> u32 {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit_at(self.position);
            self.position += 1;
        }
        value
    }

    fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    fn skip(&mut self, count: i64) {
        self.position = (self.position as i64 + count).max(0) as usize;
    }
}

/// Tampon d'écriture de bits (super-trame à cheval).
struct BitCache {
    bytes: [u8; SFRAME_CACHE_MAXSIZE],
    count: usize,
}

impl BitCache {
    fn clear(&mut self) {
        self.count = 0;
    }

    fn left(&self) -> usize {
        SFRAME_CACHE_MAXSIZE * 8 - self.count
    }

    fn put(&mut self, count: u32, value: u32) {
        for index in (0..count).rev() {
            let bit = (value >> index) & 1;
            if self.count < SFRAME_CACHE_MAXSIZE * 8 {
                let byte = &mut self.bytes[self.count >> 3];
                let shift = 7 - (self.count & 7);
                *byte = (*byte & !(1 << shift)) | ((bit as u8) << shift);
            }
            self.count += 1;
        }
    }
}

/// Impulsions du dictionnaire fixe.
struct Fixed {
    n: usize,
    x: [i32; 16],
    y: [f32; 16],
    no_repeat_mask: i32,
    pitch_lag: i32,
}

fn ceil_log2(value: i32) -> u32 {
    if value <= 1 { 0 } else { 32 - ((value - 1) as u32).leading_zeros() }
}

fn scalar_product(a: &[f32], b: &[f32], len: usize) -> f32 {
    let mut sum = 0.0f32;
    for index in 0..len {
        sum += a[index] * b[index];
    }
    sum
}

/// Polynôme d'un jeu de LSP pour la conversion LSP → LPC.
fn lsp_to_poly(lsp: &[f64], f: &mut [f64; 9], half: usize) {
    f[0] = 1.0;
    f[1] = -2.0 * lsp[0];
    for i in 2..=half {
        let value = -2.0 * lsp[2 * i - 2];
        f[i] = value * f[i - 1] + 2.0 * f[i - 2];
        for j in (2..i).rev() {
            f[j] += f[j - 1] * value + f[j - 2];
        }
        f[1] += value;
    }
}

/// LSP (domaine cosinus) → coefficients LPC.
fn lsp_to_lpc(lsp: &[f64], lpc: &mut [f32], half: usize) {
    let (mut pa, mut qa) = ([0f64; 9], [0f64; 9]);
    lsp_to_poly(lsp, &mut pa, half);
    lsp_to_poly(&lsp[1..], &mut qa, half);
    for index in (0..half).rev() {
        let paf = pa[index + 1] + pa[index];
        let qaf = qa[index + 1] - qa[index];
        lpc[index] = (0.5 * (paf + qaf)) as f32;
        lpc[2 * half - 1 - index] = (0.5 * (paf - qaf)) as f32;
    }
}

/// Filtre de synthèse LPC (récursif), même ordre des opérations que la référence : `buffer`
/// contient l'historique avant `out`.
fn lp_synthesis(buffer: &mut [f32], out: usize, coefs: &[f32], input: &[f32], length: usize, order: usize) {
    let a = coefs[0];
    let mut b = coefs[1];
    let mut c = coefs[2];
    b -= coefs[0] * coefs[0];
    c -= coefs[1] * coefs[0];
    c -= coefs[0] * b;
    let mut old0 = buffer[out - 4];
    let mut old1 = buffer[out - 3];
    let mut old2 = buffer[out - 2];
    let mut old3 = buffer[out - 1];
    let mut n = 0;
    while n + 4 <= length {
        let base = out + n;
        let (mut o0, mut o1, mut o2, mut o3) = (input[n], input[n + 1], input[n + 2], input[n + 3]);
        o0 -= coefs[2] * old1;
        o1 -= coefs[2] * old2;
        o2 -= coefs[2] * old3;
        o0 -= coefs[1] * old2;
        o1 -= coefs[1] * old3;
        o0 -= coefs[0] * old3;
        let value = coefs[3];
        o0 -= value * old0;
        o1 -= value * old1;
        o2 -= value * old2;
        o3 -= value * old3;
        let mut i = 5;
        while i < order {
            old3 = buffer[base - i];
            let value = coefs[i - 1];
            o0 -= value * old3;
            o1 -= value * old0;
            o2 -= value * old1;
            o3 -= value * old2;
            old2 = buffer[base - i - 1];
            let value = coefs[i];
            o0 -= value * old2;
            o1 -= value * old3;
            o2 -= value * old0;
            o3 -= value * old1;
            std::mem::swap(&mut old0, &mut old2);
            old1 = old3;
            i += 2;
        }
        let (t0, t1, t2) = (o0, o1, o2);
        o3 -= a * t2;
        o2 -= a * t1;
        o1 -= a * t0;
        o3 -= b * t1;
        o2 -= b * t0;
        o3 -= c * t0;
        buffer[base] = o0;
        buffer[base + 1] = o1;
        buffer[base + 2] = o2;
        buffer[base + 3] = o3;
        old0 = o0;
        old1 = o1;
        old2 = o2;
        old3 = o3;
        n += 4;
    }
    while n < length {
        let mut value = input[n];
        for i in 1..=order {
            value -= coefs[i - 1] * buffer[out + n - i];
        }
        buffer[out + n] = value;
        n += 1;
    }
}

/// Filtre à zéros LPC (excitation retrouvée) : `input` contient l'historique avant `start`.
fn lp_zero_synthesis(out: &mut [f32], coefs: &[f32], input: &[f32], start: usize, length: usize, order: usize) {
    for n in 0..length {
        let mut value = input[start + n];
        for i in 1..=order {
            value += coefs[i - 1] * input[start + n - i];
        }
        out[n] = value;
    }
}

/// Interpolation fractionnaire (dictionnaire adaptatif) : `buffer[out..]` reçoit `length`
/// valeurs calculées autour de `buffer[input..]`.
fn interpolate(
    buffer: &mut [f32],
    out: usize,
    input: usize,
    coefs: &[f32],
    precision: usize,
    frac: usize,
    filter_length: usize,
    length: usize,
) {
    for n in 0..length {
        let mut index = 0;
        let mut value = 0.0f32;
        let mut i = 0;
        while i < filter_length {
            value += buffer[input + n + i] * coefs.get(index + frac).copied().unwrap_or(0.0);
            index += precision;
            i += 1;
            value += buffer[input + n - i] * coefs.get(index - frac).copied().unwrap_or(0.0);
        }
        buffer[out + n] = value;
    }
}

fn tilt_compensation(memory: &mut f32, tilt: f32, samples: &mut [f32], size: usize) {
    let new_memory = samples[size - 1];
    for i in (1..size).rev() {
        samples[i] -= tilt * samples[i - 1];
    }
    samples[0] -= tilt * *memory;
    *memory = new_memory;
}

fn tilt_factor(lpcs: &[f32], count: usize) -> f32 {
    let rh0 = (1.0 + f64::from(scalar_product(lpcs, lpcs, count))) as f32;
    let rh1 = lpcs[0] + scalar_product(lpcs, &lpcs[1..], count - 1);
    rh1 / rh0
}

pub(crate) struct WmaVoiceDecoder {
    spec: AudioSpec,
    block_align: usize,
    // Paramètres du flux.
    vbm_tree: [i8; 25],
    spillover_bitsize: u32,
    history_nsamples: usize,
    do_apf: bool,
    denoise_strength: usize,
    denoise_tilt_corr: bool,
    dc_level: u32,
    lsps: usize,
    lsp_q_mode: bool,
    lsp_def_mode: bool,
    min_pitch_val: i32,
    max_pitch_val: i32,
    pitch_nbits: u32,
    block_pitch_nbits: u32,
    block_pitch_range: i32,
    block_delta_pitch_nbits: u32,
    block_delta_pitch_hrange: i32,
    block_conv_table: [i32; 4],
    // État des paquets.
    spillover_nbits: i64,
    has_residual_lsps: bool,
    skip_bits_next: i64,
    cache: BitCache,
    sframe_cache_size: usize,
    nb_superframes: i32,
    // État des trames.
    prev_lsps: [f64; MAX_LSPS],
    last_pitch_val: i32,
    last_acb_type: u8,
    pitch_diff_sh16: i32,
    silence_gain: f32,
    aw_idx_is_ext: bool,
    aw_pulse_range: i32,
    aw_n_pulses: [i32; 2],
    aw_first_pulse_off: [i32; 2],
    aw_next_pulse_off_cache: i32,
    frame_cntr: i32,
    gain_pred_err: [f32; 6],
    excitation_history: [f32; MAX_SIGNAL_HISTORY],
    synth_history: [f32; MAX_LSPS],
    // Post-filtre.
    transforms: Option<Transforms>,
    sin: [f32; 511],
    cos: [f32; 511],
    postfilter_agc: f32,
    dcf_mem: [f32; 2],
    zero_exc_pf: Vec<f32>,
    denoise_filter_cache: [f32; MAX_FRAMESIZE],
    denoise_filter_cache_size: usize,
    tilted_lpcs_pf: [f32; 0x82],
    denoise_coeffs_pf: [f32; 0x82],
    synth_filter_out_buf: [f32; 0x80 + MAX_LSPS],
    // Tampons de travail.
    excitation: Vec<f32>,
    synth: Vec<f32>,
    samples: [f32; MAX_SFRAMESIZE],
    planes: Vec<Vec<f32>>,
    output_len: usize,
}

impl WmaVoiceDecoder {
    pub(crate) fn new(stream: &AsfAudioStream) -> io::Result<Self> {
        let extra = &stream.extra;
        if extra.len() != 46 {
            return Err(invalid_data("Données de configuration WMA Voice invalides"));
        }
        let block_align = usize::from(stream.block_align);
        if block_align == 0 {
            return Err(invalid_data("Taille de paquet WMA Voice nulle"));
        }
        let flags = u32::from_le_bytes([extra[18], extra[19], extra[20], extra[21]]);
        let rate = stream.sample_rate;
        if rate == 0 || rate >= (i32::MAX / (256 * 37)) as u32 {
            return Err(unsupported("Fréquence WMA Voice non prise en charge"));
        }
        let denoise_strength = ((flags >> 2) & 0xF) as usize;
        if denoise_strength >= 12 {
            return Err(invalid_data("Force de débruitage WMA Voice invalide"));
        }
        let lsps = if flags & 0x1000 != 0 { 16 } else { 10 };
        // Arbre des types de trame : 17 types répartis sur 8 longueurs de code.
        let mut vbm_tree = [-1i8; 25];
        let mut counters = [0usize; 8];
        let mut tree_bits = Bits::new(&extra[22..], (extra.len() - 22) * 8);
        for frame_type in 0..17 {
            let length = tree_bits.read(3) as usize;
            if counters[length] > 3 {
                return Err(invalid_data("Arbre des trames WMA Voice invalide"));
            }
            vbm_tree[length * 3 + counters[length]] = frame_type;
            counters[length] += 1;
        }
        let rate = rate as i32;
        let min_pitch_val = ((rate << 8) / 400 + 50) >> 8;
        let max_pitch_val = ((rate << 8) * 37 / 2000 + 50) >> 8;
        let pitch_range = max_pitch_val - min_pitch_val;
        if pitch_range <= 0 {
            return Err(invalid_data("Plage de hauteur WMA Voice invalide"));
        }
        let history_nsamples = (max_pitch_val + 8) as usize;
        if min_pitch_val < 1 || history_nsamples > MAX_SIGNAL_HISTORY {
            return Err(unsupported("Fréquence WMA Voice non prise en charge"));
        }
        let block_conv_table = [
            min_pitch_val,
            (pitch_range * 25) >> 6,
            (pitch_range * 44) >> 6,
            max_pitch_val - 1,
        ];
        let block_delta_pitch_hrange = (pitch_range >> 3) & !0xF;
        if block_delta_pitch_hrange <= 0 {
            return Err(invalid_data("Plage de hauteur WMA Voice invalide"));
        }
        let block_pitch_range = block_conv_table[2]
            + block_conv_table[3]
            + 1
            + 2 * (block_conv_table[1] - 2 * min_pitch_val);
        let do_apf = flags & 1 != 0;
        let (mut sin, mut cos) = ([0f32; 511], [0f32; 511]);
        if do_apf {
            for index in 0..256 {
                cos[index] = ((index as f64 + 0.5) * (PI / (2.0 * 256.0))) as f32;
                cos[index] = cos[index].sin();
            }
            sin[255..511].copy_from_slice(&cos[..256]);
            for n in 0..255 {
                sin[n] = -sin[510 - n];
                cos[510 - n] = cos[n];
            }
        }
        let mut decoder = Self {
            spec: AudioSpec {
                sample_rate: stream.sample_rate,
                channels: 1,
                format: SampleFormat::Float,
            },
            block_align,
            vbm_tree,
            spillover_bitsize: 3 + ceil_log2(block_align as i32),
            history_nsamples,
            do_apf,
            denoise_strength,
            denoise_tilt_corr: flags & 0x40 != 0,
            dc_level: (flags >> 7) & 0xF,
            lsps,
            lsp_q_mode: flags & 0x2000 != 0,
            lsp_def_mode: flags & 0x4000 != 0,
            min_pitch_val,
            max_pitch_val,
            pitch_nbits: ceil_log2(pitch_range),
            block_pitch_nbits: ceil_log2(block_pitch_range),
            block_pitch_range,
            block_delta_pitch_nbits: 1 + ceil_log2(block_delta_pitch_hrange),
            block_delta_pitch_hrange,
            block_conv_table,
            spillover_nbits: 0,
            has_residual_lsps: false,
            skip_bits_next: 0,
            cache: BitCache {
                bytes: [0; SFRAME_CACHE_MAXSIZE],
                count: 0,
            },
            sframe_cache_size: 0,
            nb_superframes: 0,
            prev_lsps: [0.0; MAX_LSPS],
            last_pitch_val: 40,
            last_acb_type: ACB_NONE,
            pitch_diff_sh16: 0,
            silence_gain: 0.0,
            aw_idx_is_ext: false,
            aw_pulse_range: 0,
            aw_n_pulses: [0; 2],
            aw_first_pulse_off: [0; 2],
            aw_next_pulse_off_cache: 0,
            frame_cntr: 0,
            gain_pred_err: [0.0; 6],
            excitation_history: [0.0; MAX_SIGNAL_HISTORY],
            synth_history: [0.0; MAX_LSPS],
            transforms: do_apf.then(Transforms::new),
            sin,
            cos,
            postfilter_agc: 0.0,
            dcf_mem: [0.0; 2],
            zero_exc_pf: vec![0.0; MAX_SIGNAL_HISTORY + MAX_SFRAMESIZE],
            denoise_filter_cache: [0.0; MAX_FRAMESIZE],
            denoise_filter_cache_size: 0,
            tilted_lpcs_pf: [0.0; 0x82],
            denoise_coeffs_pf: [0.0; 0x82],
            synth_filter_out_buf: [0.0; 0x80 + MAX_LSPS],
            excitation: vec![0.0; EXC_PAD + MAX_SIGNAL_HISTORY + MAX_SFRAMESIZE + 12],
            synth: vec![0.0; MAX_LSPS + MAX_SFRAMESIZE],
            samples: [0.0; MAX_SFRAMESIZE],
            planes: vec![vec![0.0; 8 * MAX_SFRAMESIZE]],
            output_len: 0,
        };
        for n in 0..lsps {
            decoder.prev_lsps[n] = PI * (n as f64 + 1.0) / (lsps as f64 + 1.0);
        }
        Ok(decoder)
    }

    /// Échantillons d'une super-trame.
    pub(crate) fn samples_per_frame(&self) -> usize {
        MAX_SFRAMESIZE
    }

    pub(crate) fn planes(&self) -> AudioPlanes<'_> {
        AudioPlanes::Float(&self.planes)
    }

    /// Remise à zéro de la référence (`flush`), aussi appelée sur une super-trame débordante.
    fn flush(&mut self) {
        self.postfilter_agc = 0.0;
        self.sframe_cache_size = 0;
        self.skip_bits_next = 0;
        for n in 0..self.lsps {
            self.prev_lsps[n] = PI * (n as f64 + 1.0) / (self.lsps as f64 + 1.0);
        }
        self.excitation_history.fill(0.0);
        self.synth_history.fill(0.0);
        self.gain_pred_err.fill(0.0);
        if self.do_apf {
            self.synth_filter_out_buf[MAX_LSPS - self.lsps..MAX_LSPS].fill(0.0);
            self.dcf_mem = [0.0; 2];
            self.zero_exc_pf[..self.history_nsamples].fill(0.0);
            self.denoise_filter_cache.fill(0.0);
        }
    }

    // ----- Post-filtre -----

    /// Gain adaptatif : énergie (somme des valeurs absolues) de la parole avant post-filtre.
    fn adaptive_gain_control(&mut self, offset: usize, size: usize, alpha: f32) {
        let speech = &self.synth[offset..offset + size];
        let filtered = &self.synth_filter_out_buf[MAX_LSPS..MAX_LSPS + size];
        let (mut speech_energy, mut filtered_energy) = (0.0f32, 0.0f32);
        for i in 0..size {
            speech_energy += speech[i].abs();
            filtered_energy += filtered[i].abs();
        }
        let factor = if filtered_energy == 0.0 {
            0.0
        } else {
            ((1.0 - f64::from(alpha)) * f64::from(speech_energy) / f64::from(filtered_energy)) as f32
        };
        let mut memory = self.postfilter_agc;
        for i in 0..size {
            memory = alpha * memory + factor;
            self.samples[offset - self.lsps + i] = filtered[i] * memory;
        }
        self.postfilter_agc = memory;
    }

    /// Lissage de Kalman : meilleur point de l'historique autour de la hauteur.
    fn kalman_smoothen(&self, pitch: i32, input: usize, out: &mut [f32], size: usize) -> bool {
        let buffer = &self.zero_exc_pf;
        let first = input as i64 - i64::from(self.min_pitch_val.max(pitch - 3));
        let last = input as i64 - i64::from(self.max_pitch_val.min(pitch + 3));
        let mut optimal_gain = 0.0f32;
        let mut best = None;
        let mut position = first;
        loop {
            if position < 0 {
                break;
            }
            let start = position as usize;
            let dot = scalar_product(&buffer[input..], &buffer[start..], size);
            if dot > optimal_gain {
                optimal_gain = dot;
                best = Some(start);
            }
            position -= 1;
            if position < last {
                break;
            }
        }
        let Some(best) = best else {
            return false;
        };
        if optimal_gain <= 0.0 {
            return false;
        }
        let mut dot = scalar_product(&buffer[best..], &buffer[best..], size);
        if dot <= 0.0 {
            return false;
        }
        dot = if optimal_gain <= dot {
            (f64::from(dot) / (f64::from(dot) + 0.6 * f64::from(optimal_gain))) as f32
        } else {
            0.625
        };
        for n in 0..size {
            out[n] = buffer[best + n] + dot * (buffer[input + n] - buffer[best + n]);
        }
        true
    }

    /// Coefficients du filtre de débruitage, déduits du spectre des LPC.
    fn calc_input_response(&mut self, fcb_type: u8, remainder: usize) {
        let Some(transforms) = &self.transforms else {
            return;
        };
        let mut coeffs = self.denoise_coeffs_pf;
        let mut lpcs = [0f32; 130];
        transforms.rdft(&self.tilted_lpcs_pf, &mut lpcs);
        let (mut min, mut max) = (15.0f32, -15.0f32);
        let mut log_range = |value: f32| {
            let log = value.log10();
            max = max.max(log);
            min = min.min(log);
            log
        };
        let last_coeff = log_range(lpcs[64] * lpcs[64]);
        for n in 1..64 {
            lpcs[n] = log_range(lpcs[n * 2] * lpcs[n * 2] + lpcs[n * 2 + 1] * lpcs[n * 2 + 1]);
        }
        lpcs[0] = log_range(lpcs[0] * lpcs[0]);
        let range = max - min;
        lpcs[64] = last_coeff;
        let irange = (64.0 / f64::from(range)) as f32;
        let gain_mul = (f64::from(range)
            * if fcb_type == FCB_HARDCODED { 5.0 / 13.0 } else { 5.0 / 14.7 }) as f32;
        let angle_mul = (f64::from(gain_mul) * (8.0 * std::f64::consts::LN_10 / PI)) as f32;
        let powers = &DENOISE_POWER_TABLE[self.denoise_strength * 64..self.denoise_strength * 64 + 64];
        for n in 0..=64 {
            let position = (max - lpcs[n]) * irange - 1.0;
            let index = (position.round_ties_even() as i64).clamp(0, 63) as usize;
            let power = powers[index];
            lpcs[n] = angle_mul * power;
            let scaled = ((f64::from(power * gain_mul) - 0.0295) * 70.570526123).clamp(0.0, f64::from(i32::MAX / 2));
            let index = scaled as i32;
            coeffs[n] = if index > 127 {
                ENERGY_TABLE[127] * 1.033_166_3f32.powf((index - 127) as f32)
            } else {
                ENERGY_TABLE[index.max(0) as usize]
            };
        }
        // Transformée de Hilbert des gains, par déphasage (DCT puis DST).
        let mut lpcs_dct = [0f32; 130];
        transforms.dct_i(&lpcs, &mut lpcs_dct);
        transforms.dst_i(&lpcs_dct, &mut lpcs);
        let angle = |value: f32| (255 + (value as i32).clamp(-255, 255)) as usize;
        coeffs[0] *= self.cos[angle(lpcs[64])];
        let last_coeff = coeffs[64] * self.cos[angle(lpcs[64] - 2.0 * lpcs[63])];
        let mut n = 63;
        loop {
            let index = angle(-lpcs[64] - 2.0 * lpcs[n - 1]);
            coeffs[n * 2 + 1] = coeffs[n] * self.sin[index];
            coeffs[n * 2] = coeffs[n] * self.cos[index];
            n -= 1;
            if n == 0 {
                break;
            }
            let index = angle(lpcs[64] - 2.0 * lpcs[n - 1]);
            coeffs[n * 2 + 1] = coeffs[n] * self.sin[index];
            coeffs[n * 2] = coeffs[n] * self.cos[index];
            n -= 1;
        }
        coeffs[64] = last_coeff;
        let destination = &mut self.denoise_coeffs_pf;
        transforms.irdft(&coeffs, &mut destination[..], remainder);
        destination[remainder..128].fill(0.0);
        if self.denoise_tilt_corr {
            let mut memory = 0.0;
            destination[remainder - 1] = 0.0;
            let tilt = (-1.8 * f64::from(tilt_factor(&destination[..], remainder - 1))) as f32;
            tilt_compensation(&mut memory, tilt, &mut destination[..], remainder);
        }
        let energy = scalar_product(&destination[..], &destination[..], remainder);
        let sq = ((1.0 / 64.0) * f64::from((1.0 / energy).sqrt())) as f32;
        for value in &mut destination[..remainder] {
            *value *= sq;
        }
    }

    /// Débruitage de Wiener (filtrage fréquentiel puis recouvrement-addition).
    fn wiener_denoise(&mut self, fcb_type: u8, size: usize, lpcs: &[f32]) {
        let lsps = self.lsps;
        let mut remainder = 0;
        if fcb_type != FCB_SILENCE {
            self.tilted_lpcs_pf[0] = 1.0;
            self.tilted_lpcs_pf[1..=lsps].copy_from_slice(&lpcs[..lsps]);
            self.tilted_lpcs_pf[lsps + 1..128].fill(0.0);
            let mut memory = 0.0;
            let tilt = (0.7 * f64::from(tilt_factor(lpcs, lsps))) as f32;
            tilt_compensation(&mut memory, tilt, &mut self.tilted_lpcs_pf, lsps + 2);
            remainder = (127 - size).min(size - 1);
            self.calc_input_response(fcb_type, remainder);
            // Produit des spectres de 128 points non normalisés (référence) = 128 × convolution
            // circulaire ; les supports (taille + reste < 128) la rendent linéaire.
            let mut input = [0f64; MAX_FRAMESIZE / 2];
            for (value, &sample) in input.iter_mut().zip(&self.synth_filter_out_buf[MAX_LSPS..MAX_LSPS + size]) {
                *value = f64::from(sample);
            }
            let coeffs = &self.denoise_coeffs_pf;
            let synth_pf = &mut self.synth_filter_out_buf[MAX_LSPS..];
            let mut values = [0f64; 128];
            for (m, &sample) in input[..size].iter().enumerate() {
                for (slot, &coeff) in values[m..m + remainder].iter_mut().zip(&coeffs[..remainder]) {
                    *slot += sample * f64::from(coeff);
                }
            }
            for (slot, value) in synth_pf[..128].iter_mut().zip(&values) {
                *slot = (128.0 * value) as f32;
            }
        }
        let synth_pf = &mut self.synth_filter_out_buf[MAX_LSPS..];
        if self.denoise_filter_cache_size > 0 {
            let limit = self.denoise_filter_cache_size.min(size);
            for n in 0..limit {
                synth_pf[n] += self.denoise_filter_cache[n];
            }
            self.denoise_filter_cache_size -= limit;
            let kept = self.denoise_filter_cache_size.min(MAX_FRAMESIZE.saturating_sub(size));
            self.denoise_filter_cache.copy_within(size..size + kept, 0);
        }
        if fcb_type != FCB_SILENCE {
            let limit = remainder.min(self.denoise_filter_cache_size);
            for n in 0..limit {
                self.denoise_filter_cache[n] += synth_pf[size + n];
            }
            if limit < remainder {
                self.denoise_filter_cache[limit..remainder].copy_from_slice(&synth_pf[size + limit..size + remainder]);
                self.denoise_filter_cache_size = remainder;
            }
        }
    }

    /// Post-filtre d'une demi-trame : `synth_offset` dans `synth`, `exc_offset` dans `zero_exc_pf`.
    fn postfilter(&mut self, synth_offset: usize, size: usize, lpcs: &[f32], exc_offset: usize, fcb_type: u8, pitch: i32) {
        let lsps = self.lsps;
        let mut zero_out = [0f32; MAX_FRAMESIZE / 2];
        lp_zero_synthesis(&mut zero_out, lpcs, &self.synth, synth_offset, size, lsps);
        self.zero_exc_pf[exc_offset..exc_offset + size].copy_from_slice(&zero_out[..size]);
        let mut smoothed = [0f32; MAX_FRAMESIZE / 2];
        let use_smoothed = fcb_type >= FCB_AW_PULSES && self.kalman_smoothen(pitch, exc_offset, &mut smoothed, size);
        let input: &[f32] = if use_smoothed {
            &smoothed[..size]
        } else {
            &self.zero_exc_pf[exc_offset..exc_offset + size]
        };
        let mut input_copy = [0f32; MAX_FRAMESIZE / 2];
        input_copy[..size].copy_from_slice(input);
        lp_synthesis(&mut self.synth_filter_out_buf, MAX_LSPS, lpcs, &input_copy, size, lsps);
        self.synth_filter_out_buf
            .copy_within(MAX_LSPS + size - lsps..MAX_LSPS + size, MAX_LSPS - lsps);
        self.wiener_denoise(fcb_type, size, lpcs);
        self.adaptive_gain_control(synth_offset, size, 0.99);
        if self.dc_level > 8 {
            // Passe-haut d'ordre 2 contre la composante continue.
            let zero = [-1.99997f32, 1.0];
            let pole = [-1.933_073_5f32, 0.935_891_96];
            let gain = 0.939_805_8f32;
            let start = synth_offset - lsps;
            for sample in &mut self.samples[start..start + size] {
                let tmp = gain * *sample - pole[0] * self.dcf_mem[0] - pole[1] * self.dcf_mem[1];
                *sample = tmp + zero[0] * self.dcf_mem[0] + zero[1] * self.dcf_mem[1];
                self.dcf_mem[1] = self.dcf_mem[0];
                self.dcf_mem[0] = tmp;
            }
        }
    }
}

/// `av_clip` : bornes appliquées dans cet ordre, sans exiger `min <= max`.
fn clip(value: i32, min: i32, max: i32) -> i32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Déquantification multi-étages des LSP.
fn dequant_lsps(
    lsps: &mut [f64],
    num: usize,
    values: &[u16],
    sizes: &[u16],
    table: &[u8],
    mul: &[f64],
    base: &[f64],
) {
    lsps[..num].fill(0.0);
    let mut offset = 0;
    for n in 0..values.len() {
        let row = offset + usize::from(values[n]) * num;
        for m in 0..num {
            lsps[m] += base[n] + mul[n] * f64::from(table.get(row + m).copied().unwrap_or(0));
        }
        offset += usize::from(sizes[n]) * num;
    }
}

fn lsp10i(bits: &mut Bits<'_>, lsps: &mut [f64]) {
    let values = [bits.read(8) as u16, bits.read(6) as u16, bits.read(5) as u16, bits.read(5) as u16];
    let mul = [5.2187144800e-3, 1.4626986422e-3, 9.6179549166e-4, 1.1325736225e-3];
    let base = [PI * -2.15522e-1, PI * -6.1646e-2, PI * -3.3486e-2, PI * -5.7408e-2];
    dequant_lsps(lsps, 10, &values, &[256, 64, 32, 32], &DQ_LSP10I, &mul, &base);
}

fn lsp16i(bits: &mut Bits<'_>, lsps: &mut [f64]) {
    let values = [
        bits.read(8) as u16,
        bits.read(6) as u16,
        bits.read(7) as u16,
        bits.read(6) as u16,
        bits.read(7) as u16,
    ];
    let mul = [3.3439586280e-3, 6.9908173703e-4, 3.3216608306e-3, 1.0334960326e-3, 3.1899104283e-3];
    let base = [PI * -1.27576e-1, PI * -2.4292e-2, PI * -1.28094e-1, PI * -3.2128e-2, PI * -1.29816e-1];
    dequant_lsps(lsps, 5, &values[..2], &[256, 64], &DQ_LSP16I1, &mul[..2], &base[..2]);
    dequant_lsps(&mut lsps[5..], 5, &values[2..4], &[128, 64], &DQ_LSP16I2, &mul[2..4], &base[2..4]);
    dequant_lsps(&mut lsps[10..], 6, &values[4..], &[128], &DQ_LSP16I3, &mul[4..], &base[4..]);
}

/// LSP résiduelles : LSP indépendantes de la dernière trame, puis tables d'interpolation et
/// résidus des deux premières.
fn lsp_residual(
    bits: &mut Bits<'_>,
    count: usize,
    i_lsps: &mut [f64],
    old: &[f64],
    a1: &mut [f64; 32],
    a2: &mut [f64; 32],
    q_mode: bool,
) {
    if count == 10 {
        lsp10i(bits, i_lsps);
    } else {
        lsp16i(bits, i_lsps);
    }
    let interpol = bits.read(5) as usize;
    let table: &[f32] = match (count, q_mode) {
        (10, false) => &LSP10_INTERCOEFF_A,
        (10, true) => &LSP10_INTERCOEFF_B,
        (_, false) => &LSP16_INTERCOEFF_A,
        (_, true) => &LSP16_INTERCOEFF_B,
    };
    let width = if count == 10 { 6 } else { 7 };
    let values = [bits.read(7) as u16, bits.read(width) as u16, bits.read(width) as u16];
    let row = interpol * 2 * count;
    for n in 0..count {
        let delta = old[n] - i_lsps[n];
        a1[n] = f64::from(table[row + n]) * delta + i_lsps[n];
        a1[count + n] = f64::from(table[row + count + n]) * delta + i_lsps[n];
    }
    if count == 10 {
        let mul = [2.5807601174e-3, 1.2354460219e-3, 1.1763821673e-3];
        let base = [PI * -1.07448e-1, PI * -5.2706e-2, PI * -5.1634e-2];
        dequant_lsps(a2, 20, &values, &[128, 64, 64], &DQ_LSP10R, &mul, &base);
    } else {
        let mul = [1.2232979501e-3, 1.4062241527e-3, 1.6114744851e-3];
        let base = [PI * -5.5830e-2, PI * -5.2908e-2, PI * -5.4776e-2];
        dequant_lsps(a2, 10, &values[..1], &[128], &DQ_LSP16R1, &mul[..1], &base[..1]);
        dequant_lsps(&mut a2[10..], 10, &values[1..2], &[128], &DQ_LSP16R2, &mul[1..2], &base[1..2]);
        dequant_lsps(&mut a2[20..], 12, &values[2..], &[128], &DQ_LSP16R3, &mul[2..], &base[2..]);
    }
}

/// Bornes, écart minimal et ordre des LSP.
fn stabilize_lsps(lsps: &mut [f64], num: usize) {
    lsps[0] = lsps[0].max(0.0015 * PI);
    for n in 1..num {
        lsps[n] = lsps[n].max(lsps[n - 1] + 0.0125 * PI);
    }
    lsps[num - 1] = lsps[num - 1].min(0.9985 * PI);
    for n in 1..num {
        if lsps[n] < lsps[n - 1] {
            for m in 1..num {
                let value = lsps[m];
                let mut l = m as isize - 1;
                while l >= 0 && lsps[l as usize] > value {
                    lsps[l as usize + 1] = lsps[l as usize];
                    l -= 1;
                }
                lsps[(l + 1) as usize] = value;
            }
            break;
        }
    }
}

/// Index pseudo-aléatoire du bruit de confort, dans [0, 1000 - taille].
fn prng(frame_cntr: i32, block_num: usize, block_size: usize) -> usize {
    const DIVISORS: [[u32; 2]; 9] = [
        [8332, 2_147_483_649],
        [4545, 0],
        [3124, 2_952_790_016],
        [2380, 3_067_833_795],
        [1922, 3_799_394_150],
        [1612, 3_186_588_659],
        [1388, 3_221_225_496],
        [1219, 1_676_084_800],
        [1086, 3_641_385_345],
    ];
    let mut x = (block_num as u32).wrapping_mul(1877).wrapping_add(frame_cntr as u32);
    if x >= 0xFFFF {
        x -= 0xFFFF;
    }
    let y = x.wrapping_sub(9 * ((477_218_589u64 * u64::from(x)) >> 32) as u32);
    let row = DIVISORS[y as usize % 9];
    let z = x
        .wrapping_mul(row[0])
        .wrapping_add(((u64::from(x) * u64::from(row[1])) >> 32) as u32) as u16;
    usize::from(z) % (1000 - block_size)
}

/// Impulsions répétées à la hauteur, comme le dictionnaire fixe de la référence.
fn set_fixed_vector(out: &mut [f32], fixed: &Fixed, size: usize) {
    for i in 0..fixed.n {
        let mut x = fixed.x[i];
        let repeats = (fixed.no_repeat_mask >> i) & 1 == 0;
        let y = fixed.y[i];
        if fixed.pitch_lag > 0 {
            loop {
                if x < 0 || x as usize >= size {
                    break;
                }
                out[x as usize] += y;
                x += fixed.pitch_lag;
                if !(repeats && (x as usize) < size) {
                    break;
                }
            }
        }
    }
}

impl WmaVoiceDecoder {
    /// Type de trame : codes « 11 » répétés puis deux bits.
    fn frame_type(&self, bits: &mut Bits<'_>) -> Option<FrameDesc> {
        let mut groups = 0;
        let code = loop {
            let value = bits.read(2) as usize;
            if value < 3 {
                break 3 * groups + value;
            }
            groups += 1;
            if groups == 6 {
                break 18 + bits.read(2) as usize;
            }
        };
        let index = self.vbm_tree[code];
        (index >= 0).then(|| FRAME_DESCS[index as usize])
    }

    fn aw_parse_coords(&mut self, bits: &mut Bits<'_>, pitch: &[i32; 8]) -> io::Result<()> {
        if pitch[0] <= 0 || pitch[1] <= 0 {
            return Err(invalid_data("Hauteur WMA Voice invalide"));
        }
        self.aw_idx_is_ext = false;
        let mut index = bits.read(6) as usize;
        if index >= 54 {
            self.aw_idx_is_ext = true;
            index += (index - 54) * 3 + bits.read(2) as usize;
        }
        let start = AW_START_OFFSET[index];
        self.aw_pulse_range = if pitch[0].min(pitch[1]) > 32 { 24 } else { 16 };
        let mut offset = start;
        while offset < 0 {
            offset += pitch[0];
        }
        let half = (MAX_FRAMESIZE / 2) as i32;
        self.aw_n_pulses[0] = (pitch[0] - 1 + half - offset) / pitch[0];
        self.aw_first_pulse_off[0] = offset - self.aw_pulse_range / 2;
        offset += self.aw_n_pulses[0] * pitch[0];
        self.aw_n_pulses[1] = (pitch[1] - 1 + MAX_FRAMESIZE as i32 - offset) / pitch[1];
        self.aw_first_pulse_off[1] = offset - (MAX_FRAMESIZE as i32 + self.aw_pulse_range) / 2;
        if start < half {
            while self.aw_first_pulse_off[1] - pitch[1] + self.aw_pulse_range > 0 {
                self.aw_first_pulse_off[1] -= pitch[1];
            }
            if start < 0 {
                while self.aw_first_pulse_off[0] - pitch[0] + self.aw_pulse_range > 0 {
                    self.aw_first_pulse_off[0] -= pitch[0];
                }
            }
        }
        Ok(())
    }

    /// Second jeu d'impulsions ; `false` si aucune position libre (bloc masqué par du bruit).
    fn aw_pulse_set2(&mut self, bits: &mut Bits<'_>, block: usize, fixed: &mut Fixed) -> bool {
        let lag = fixed.pitch_lag;
        if lag <= 0 {
            return false;
        }
        let half = (MAX_FRAMESIZE / 2) as i32;
        let mut pulse_off = self.aw_first_pulse_off[block];
        if self.aw_n_pulses[block] > 0 {
            while pulse_off + self.aw_pulse_range < 1 {
                pulse_off += lag;
            }
        }
        let range;
        if self.aw_n_pulses[0] > 0 {
            if block == 0 {
                range = 32;
            } else {
                range = 8;
                if self.aw_n_pulses[block] > 0 {
                    pulse_off = self.aw_next_pulse_off_cache;
                }
            }
        } else {
            range = 16;
        }
        let mut pulse_start = if self.aw_n_pulses[block] > 0 { pulse_off - range / 2 } else { 0 };
        // Masque des 80 positions (16 par mot, bit de poids fort en premier), avec deux mots
        // de garde de part et d'autre.
        let mut mask = [0u16; 9];
        mask[2..7].fill(0xFFFF);
        let word = |index: i32| (index >> 4) + 2;
        if self.aw_n_pulses[block] > 0 {
            let mut index = pulse_off;
            while index < half {
                let mut slot = word(index);
                if !(0..9).contains(&slot) {
                    break;
                }
                let first_shift = 16 - (index & 15);
                mask[slot as usize] &= (0xFFFFu32 << first_shift) as u16;
                slot += 1;
                let exclude = self.aw_pulse_range - first_shift;
                if exclude >= 16 {
                    if let Some(value) = mask.get_mut(slot as usize) {
                        *value = 0;
                    }
                    slot += 1;
                    if let Some(value) = mask.get_mut(slot as usize) {
                        *value &= (0xFFFFu32 >> (exclude - 16).min(31)) as u16;
                    }
                } else if let Some(value) = mask.get_mut(slot as usize) {
                    *value &= (0xFFFFu32 >> exclude.max(0)) as u16;
                }
                index += lag;
            }
        }
        let width = if self.aw_n_pulses[0] > 0 { 5 - 2 * block as u32 } else { 4 };
        let target = bits.read(width) as i32;
        let mut found = 0;
        let mut start_off = 0;
        while found <= target {
            let mut index = pulse_start;
            while index < 0 {
                index += lag;
            }
            if index >= half {
                // Première position libre depuis le début.
                let Some(first) = (0..5).find(|&k| mask[k + 2] != 0) else {
                    return false;
                };
                index = 16 * first as i32 + mask[first + 2].leading_zeros() as i32;
            }
            let slot = word(index) as usize;
            let bit = 0x8000u16 >> (index & 15);
            if mask[slot] & bit != 0 {
                mask[slot] &= !bit;
                found += 1;
                start_off = index;
            }
            pulse_start += 1;
        }
        if fixed.n < fixed.x.len() {
            fixed.x[fixed.n] = start_off;
            fixed.y[fixed.n] = if bits.bit() { -1.0 } else { 1.0 };
            fixed.n += 1;
        }
        let rest = (half - start_off) % lag;
        self.aw_next_pulse_off_cache = if rest != 0 { lag - rest } else { 0 };
        true
    }

    fn aw_pulse_set1(&mut self, bits: &mut Bits<'_>, block: usize, fixed: &mut Fixed) {
        let width = 12 - 2 * u32::from(self.aw_idx_is_ext && block == 0);
        let mut value = bits.read(width) as i32;
        if self.aw_n_pulses[block] > 0 {
            let (count, v_mask, i_mask, shift) =
                if self.aw_pulse_range == 24 { (3, 8, 7, 4) } else { (4, 4, 3, 3) };
            for n in (0..count).rev() {
                let y = if value & v_mask != 0 { -1.0 } else { 1.0 };
                let mut x = (value & i_mask) * count + n + self.aw_first_pulse_off[block];
                if fixed.pitch_lag > 0 {
                    while x < 0 {
                        x += fixed.pitch_lag;
                    }
                }
                if (0..(MAX_FRAMESIZE / 2) as i32).contains(&x) && fixed.n < fixed.x.len() {
                    fixed.x[fixed.n] = x;
                    fixed.y[fixed.n] = y;
                    fixed.n += 1;
                }
                value >>= shift;
            }
        } else {
            let num2 = (value & 0x1FF) >> 1;
            let (delta, index) = if num2 < 79 {
                (1, num2 + 1)
            } else if num2 < 2 * 78 {
                (3, num2 + 1 - 77)
            } else if num2 < 3 * 77 {
                (5, num2 + 1 - 2 * 76)
            } else {
                (7, num2 + 1 - 3 * 75)
            };
            let v = if value & 0x200 != 0 { -1.0 } else { 1.0 };
            if fixed.n + 2 <= fixed.x.len() {
                fixed.no_repeat_mask |= 3 << fixed.n;
                fixed.x[fixed.n] = index - delta;
                fixed.y[fixed.n] = v;
                fixed.x[fixed.n + 1] = index;
                fixed.y[fixed.n + 1] = if value & 1 != 0 { -v } else { v };
                fixed.n += 2;
            }
        }
    }

    fn synth_block_hardcoded(&mut self, bits: &mut Bits<'_>, block: usize, size: usize, fcb_type: u8, exc: usize) {
        let (index, gain) = if fcb_type == FCB_SILENCE {
            (prng(self.frame_cntr, block, size), self.silence_gain)
        } else {
            let index = bits.read(8) as usize;
            (index, GAIN_UNIVERSAL[bits.read(6) as usize])
        };
        self.gain_pred_err.fill(0.0);
        for n in 0..size {
            self.excitation[exc + n] = STD_CODEBOOK[(index + n).min(999)] * gain;
        }
    }

    fn synth_block_fcb_acb(
        &mut self,
        bits: &mut Bits<'_>,
        block: usize,
        size: usize,
        pitch_sh2: i32,
        desc: FrameDesc,
        exc: usize,
    ) -> io::Result<()> {
        const GAIN_COEFF: [f32; 6] = [0.8169, -0.06545, 0.1726, 0.0185, -0.0359, 0.0458];
        let mut pulses = [0f32; MAX_FRAMESIZE / 2];
        let mut fixed = Fixed {
            n: 0,
            x: [0; 16],
            y: [0.0; 16],
            no_repeat_mask: 0,
            pitch_lag: pitch_sh2 >> 2,
        };
        if desc.fcb_type == FCB_AW_PULSES {
            self.aw_pulse_set1(bits, block, &mut fixed);
            if !self.aw_pulse_set2(bits, block, &mut fixed) {
                // Bloc masqué par du bruit de confort.
                let index = prng(self.frame_cntr, block, size);
                for n in 0..size {
                    self.excitation[exc + n] = STD_CODEBOOK[(index + n).min(999)] * self.silence_gain;
                }
                bits.skip(8);
                return Ok(());
            }
        } else {
            let offset_bits = 5 - u32::from(desc.log_n_blocks);
            fixed.no_repeat_mask = -1;
            for n in 0..5 {
                let sign = if bits.bit() { 1.0 } else { -1.0 };
                let first = bits.read(offset_bits) as i32;
                fixed.x[fixed.n] = n + 5 * first;
                fixed.y[fixed.n] = sign;
                fixed.n += 1;
                if n < i32::from(desc.dbl_pulses) {
                    let second = bits.read(offset_bits) as i32;
                    fixed.x[fixed.n] = n + 5 * second;
                    fixed.y[fixed.n] = if first < second { -sign } else { sign };
                    fixed.n += 1;
                }
            }
        }
        set_fixed_vector(&mut pulses, &fixed, size);

        let index = bits.read(7) as usize;
        let prediction = scalar_product(&self.gain_pred_err, &GAIN_COEFF, 6);
        let fcb_gain =
            ((f64::from(prediction) - 5.2409161640 + f64::from(GAIN_CODEBOOK_FCB[index])) as f32).exp();
        let acb_gain = GAIN_CODEBOOK_ACB[index];
        let pred_err = GAIN_CODEBOOK_FCB[index].clamp(-2.995_732_3, 1.609_438);
        let weight = 8 >> desc.log_n_blocks;
        self.gain_pred_err.copy_within(0..6 - weight, weight);
        self.gain_pred_err[..weight].fill(pred_err);

        let buffer = &mut self.excitation;
        if desc.acb_type == ACB_ASYMMETRIC {
            let mut n = 0;
            while n < size {
                let absolute = (block * size + n) as i32;
                let pitch_sh16 = (self.last_pitch_val << 16)
                    .wrapping_add(self.pitch_diff_sh16.wrapping_mul(absolute));
                let pitch = pitch_sh16.wrapping_add(0x6FFF) >> 16;
                let index_sh16 = (pitch << 16)
                    .wrapping_sub(pitch_sh16)
                    .wrapping_mul(8)
                    .wrapping_add(0x58000);
                let frac = index_sh16 >> 16;
                let length = if self.pitch_diff_sh16 != 0 {
                    let next = if self.pitch_diff_sh16 > 0 {
                        index_sh16 & !0xFFFF
                    } else {
                        index_sh16.wrapping_add(0x10000) & !0xFFFF
                    };
                    clip((index_sh16 - next) / self.pitch_diff_sh16 / 8, 1, (size - n) as i32) as usize
                } else {
                    size
                };
                let source = exc as i64 + n as i64 - i64::from(pitch);
                if source < 9 || !(1..17).contains(&frac) {
                    return Err(invalid_data("Hauteur WMA Voice invalide"));
                }
                interpolate(buffer, exc + n, source as usize, &IPOL1_COEFFS, 17, frac as usize, 9, length);
                n += length;
            }
        } else {
            let block_pitch = pitch_sh2 >> 2;
            let frac = (pitch_sh2 & 3) as usize;
            let source = exc as i64 - i64::from(block_pitch);
            if source < 8 || block_pitch <= 0 {
                return Err(invalid_data("Hauteur WMA Voice invalide"));
            }
            if frac != 0 {
                interpolate(buffer, exc, source as usize, &IPOL2_COEFFS, 4, frac, 8, size);
            } else {
                for i in 0..size {
                    buffer[exc + i] = buffer[source as usize + i];
                }
            }
        }
        for i in 0..size {
            buffer[exc + i] = acb_gain * buffer[exc + i] + fcb_gain * pulses[i];
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn synth_block(
        &mut self,
        bits: &mut Bits<'_>,
        block: usize,
        size: usize,
        pitch_sh2: i32,
        lsps: &[f64; MAX_LSPS],
        prev_lsps: &[f64; MAX_LSPS],
        desc: FrameDesc,
        exc: usize,
        synth: usize,
    ) -> io::Result<()> {
        if desc.acb_type == ACB_NONE {
            self.synth_block_hardcoded(bits, block, size, desc.fcb_type, exc);
        } else {
            self.synth_block_fcb_acb(bits, block, size, pitch_sh2, desc, exc)?;
        }
        let fac = ((block as f64 + 0.5) / f64::from(desc.n_blocks)) as f32;
        let mut i_lsps = [0f64; MAX_LSPS];
        for n in 0..self.lsps {
            i_lsps[n] = (prev_lsps[n] + f64::from(fac) * (lsps[n] - prev_lsps[n])).cos();
        }
        let mut lpcs = [0f32; MAX_LSPS];
        lsp_to_lpc(&i_lsps, &mut lpcs, self.lsps >> 1);
        lp_synthesis(&mut self.synth, synth, &lpcs, &self.excitation[exc..exc + size], size, self.lsps);
        Ok(())
    }

    fn synth_frame(
        &mut self,
        bits: &mut Bits<'_>,
        frame: usize,
        lsps: &[f64; MAX_LSPS],
        prev_lsps: &[f64; MAX_LSPS],
    ) -> io::Result<()> {
        let desc = self
            .frame_type(bits)
            .ok_or_else(|| invalid_data("Type de trame WMA Voice invalide"))?;
        let n_blocks = usize::from(desc.n_blocks);
        let block_size = MAX_FRAMESIZE / n_blocks;
        let mut pitch = [i32::MAX; 8];
        let mut cur_pitch_val = 0;
        if desc.acb_type == ACB_ASYMMETRIC {
            let blocks_x2 = (n_blocks << 1) as i32;
            let log_blocks_x2 = u32::from(desc.log_n_blocks) + 1;
            cur_pitch_val =
                (self.min_pitch_val + bits.read(self.pitch_nbits) as i32).min(self.max_pitch_val - 1);
            if self.last_acb_type == ACB_NONE
                || 20 * (cur_pitch_val - self.last_pitch_val).abs() > cur_pitch_val + self.last_pitch_val
            {
                self.last_pitch_val = cur_pitch_val;
            }
            for n in 0..n_blocks {
                let fac = (n * 2 + 1) as i32;
                pitch[n] = (fac * cur_pitch_val + (blocks_x2 - fac) * self.last_pitch_val + n_blocks as i32)
                    >> log_blocks_x2;
            }
            self.pitch_diff_sh16 = (cur_pitch_val - self.last_pitch_val) * (1 << 16) / MAX_FRAMESIZE as i32;
        }
        match desc.fcb_type {
            FCB_SILENCE => self.silence_gain = GAIN_SILENCE[bits.read(8) as usize],
            FCB_AW_PULSES => self.aw_parse_coords(bits, &pitch)?,
            _ => {}
        }
        let mut last_block_pitch = 0;
        let exc_base = EXC_PAD + self.history_nsamples + frame * MAX_FRAMESIZE;
        let synth_base = self.lsps + frame * MAX_FRAMESIZE;
        for n in 0..n_blocks {
            let pitch_sh2 = match desc.acb_type {
                ACB_HAMMING => {
                    let table = self.block_conv_table;
                    let t1 = (table[1] - table[0]) << 2;
                    let t2 = (table[2] - table[1]) << 1;
                    let t3 = table[3] - table[2] + 1;
                    let mut block_pitch = if n == 0 {
                        bits.read(self.block_pitch_nbits) as i32
                    } else {
                        last_block_pitch - self.block_delta_pitch_hrange
                            + bits.read(self.block_delta_pitch_nbits) as i32
                    };
                    last_block_pitch = clip(
                        block_pitch,
                        self.block_delta_pitch_hrange,
                        self.block_pitch_range - self.block_delta_pitch_hrange,
                    );
                    let sh2 = if block_pitch < t1 {
                        (table[0] << 2) + block_pitch
                    } else {
                        block_pitch -= t1;
                        if block_pitch < t2 {
                            (table[1] << 2) + (block_pitch << 1)
                        } else {
                            block_pitch -= t2;
                            if block_pitch < t3 { (table[2] + block_pitch) << 2 } else { table[3] << 2 }
                        }
                    };
                    pitch[n] = sh2 >> 2;
                    sh2
                }
                ACB_ASYMMETRIC => pitch[n] << 2,
                _ => 0,
            };
            self.synth_block(
                bits,
                n,
                block_size,
                pitch_sh2,
                lsps,
                prev_lsps,
                desc,
                exc_base + n * block_size,
                synth_base + n * block_size,
            )?;
        }
        if self.do_apf {
            if desc.fcb_type >= FCB_AW_PULSES && pitch[0] == i32::MAX {
                return Err(invalid_data("Hauteur WMA Voice absente"));
            }
            let half = self.lsps >> 1;
            let mut i_lsps = [0f64; MAX_LSPS];
            let mut lpcs = [0f32; MAX_LSPS];
            for n in 0..self.lsps {
                i_lsps[n] = (0.5 * (prev_lsps[n] + lsps[n])).cos();
            }
            lsp_to_lpc(&i_lsps, &mut lpcs, half);
            let exc = self.history_nsamples + MAX_FRAMESIZE * frame;
            self.postfilter(synth_base, 80, &lpcs, exc, desc.fcb_type, pitch[0]);
            for n in 0..self.lsps {
                i_lsps[n] = lsps[n].cos();
            }
            lsp_to_lpc(&i_lsps, &mut lpcs, half);
            self.postfilter(synth_base + 80, 80, &lpcs, exc + 80, desc.fcb_type, pitch[0]);
        } else {
            let start = frame * MAX_FRAMESIZE;
            self.samples[start..start + MAX_FRAMESIZE]
                .copy_from_slice(&self.synth[synth_base..synth_base + MAX_FRAMESIZE]);
        }
        self.frame_cntr += 1;
        if self.frame_cntr >= 0xFFFF {
            self.frame_cntr -= 0xFFFF;
        }
        self.last_acb_type = desc.acb_type;
        self.last_pitch_val = match desc.acb_type {
            ACB_NONE => 0,
            ACB_ASYMMETRIC => cur_pitch_val,
            _ => pitch[n_blocks - 1],
        };
        Ok(())
    }

    /// Super-trame : trois trames, précédées des LSP résiduelles éventuelles. Les échantillons
    /// produits sont ajoutés à la sortie.
    fn synth_superframe(&mut self, bits: &mut Bits<'_>) -> io::Result<()> {
        let lsps_count = self.lsps;
        let history = self.history_nsamples;
        self.synth[..lsps_count].copy_from_slice(&self.synth_history[..lsps_count]);
        self.excitation[EXC_PAD..EXC_PAD + history].copy_from_slice(&self.excitation_history[..history]);
        if !bits.bit() {
            return Err(unsupported("WMA Pro dans WMA Voice non pris en charge"));
        }
        let mut n_samples = MAX_SFRAMESIZE;
        if bits.bit() {
            n_samples = bits.read(12) as usize;
            if n_samples > MAX_SFRAMESIZE {
                return Err(invalid_data("Super-trame WMA Voice trop longue"));
            }
        }
        let definition = usize::from(self.lsp_def_mode);
        let mean: &[f64] = if lsps_count == 16 {
            &MEAN_LSF16[definition * 16..definition * 16 + 16]
        } else {
            &MEAN_LSF10[definition * 10..definition * 10 + 10]
        };
        let mut lsps = [[0f64; MAX_LSPS]; 3];
        if self.has_residual_lsps {
            let mut previous = [0f64; MAX_LSPS];
            for n in 0..lsps_count {
                previous[n] = self.prev_lsps[n] - mean[n];
            }
            let (mut a1, mut a2) = ([0f64; 32], [0f64; 32]);
            lsp_residual(bits, lsps_count, &mut lsps[2], &previous, &mut a1, &mut a2, self.lsp_q_mode);
            for n in 0..lsps_count {
                lsps[0][n] = mean[n] + (a1[n] - a2[n * 2]);
                lsps[1][n] = mean[n] + (a1[lsps_count + n] - a2[n * 2 + 1]);
                lsps[2][n] += mean[n];
            }
            for set in &mut lsps {
                stabilize_lsps(set, lsps_count);
            }
        }
        for n in 0..3 {
            if !self.has_residual_lsps {
                if lsps_count == 10 {
                    lsp10i(bits, &mut lsps[n]);
                } else {
                    lsp16i(bits, &mut lsps[n]);
                }
                for m in 0..lsps_count {
                    lsps[n][m] += mean[m];
                }
                stabilize_lsps(&mut lsps[n], lsps_count);
            }
            let previous = if n == 0 { self.prev_lsps } else { lsps[n - 1] };
            let current = lsps[n];
            self.synth_frame(bits, n, &current, &previous)?;
        }
        if bits.bit() {
            let count = bits.read(4);
            bits.skip(10 * (i64::from(count) + 1));
        }
        if bits.left() < 0 {
            self.flush();
            return Err(invalid_data("Super-trame WMA Voice tronquée"));
        }
        let start = self.output_len;
        let plane = &mut self.planes[0];
        if plane.len() < start + n_samples {
            plane.resize(2 * (start + n_samples), 0.0);
        }
        plane[start..start + n_samples].copy_from_slice(&self.samples[..n_samples]);
        self.output_len += n_samples;
        self.prev_lsps = lsps[2];
        self.synth_history[..lsps_count]
            .copy_from_slice(&self.synth[MAX_SFRAMESIZE..MAX_SFRAMESIZE + lsps_count]);
        self.excitation_history[..history]
            .copy_from_slice(&self.excitation[EXC_PAD + MAX_SFRAMESIZE..EXC_PAD + MAX_SFRAMESIZE + history]);
        if self.do_apf {
            self.zero_exc_pf.copy_within(MAX_SFRAMESIZE..MAX_SFRAMESIZE + history, 0);
        }
        Ok(())
    }

    /// Copie `count` bits du lecteur vers le tampon des données à cheval, comme la référence :
    /// rien si le paquet ou le tampon manque de place ; les octets alignés sont pris à partir
    /// de la fin du paquet, sans avancer le lecteur.
    fn copy_bits(&mut self, bits: &mut Bits<'_>, count: i64) {
        let remaining = bits.left();
        if remaining < count || count < 0 || count as usize > self.cache.left() {
            return;
        }
        let unaligned = (remaining & 7).min(count);
        let bytes = remaining >> 3;
        if unaligned > 0 {
            let value = bits.read(unaligned as u32);
            self.cache.put(unaligned as u32, value);
        }
        let start = (bits.size as i64 / 8 - bytes) * 8;
        let length = (count - unaligned).min(bytes * 8);
        for index in 0..length {
            let bit = bits.bit_at((start + index) as usize);
            self.cache.put(1, bit);
        }
    }

    /// Un appel de la référence sur `buffer` (reste du paquet) : rend les octets consommés.
    fn decode_call(&mut self, buffer: &[u8], new_packet: bool) -> io::Result<usize> {
        let size = buffer.len();
        let mut bits = Bits::new(buffer, size * 8);
        if new_packet {
            if size == 0 {
                self.spillover_nbits = 0;
                self.nb_superframes = 0;
            } else {
                self.nb_superframes = self.parse_packet_header(&mut bits)?;
            }
            if self.sframe_cache_size > 0 {
                let count = bits.position as i64;
                if count + self.spillover_nbits > size as i64 * 8 {
                    self.spillover_nbits = size as i64 * 8 - count;
                }
                let spillover = self.spillover_nbits;
                self.copy_bits(&mut bits, spillover);
                let bytes = self.cache.bytes;
                let mut cached = Bits::new(&bytes, self.cache.count);
                self.sframe_cache_size = 0;
                if self.synth_superframe(&mut cached).is_ok() {
                    let consumed = count + spillover;
                    self.skip_bits_next = consumed & 7;
                    return Ok((consumed >> 3) as usize);
                }
                // Resynchronisation, au calcul près de la référence.
                let position = bits.position as i64;
                bits.skip(spillover - count + position);
            } else if self.spillover_nbits > 0 {
                bits.skip(self.spillover_nbits);
            }
        } else if self.skip_bits_next > 0 {
            bits.skip(self.skip_bits_next);
        }
        self.sframe_cache_size = 0;
        self.skip_bits_next = 0;
        let left = bits.left();
        let remaining = self.nb_superframes;
        self.nb_superframes -= 1;
        if remaining == 0 {
            return Ok(size);
        }
        if self.nb_superframes > 0 {
            self.synth_superframe(&mut bits)?;
            let count = bits.position as i64;
            self.skip_bits_next = count & 7;
            return Ok((count >> 3) as usize);
        }
        if left > 0 {
            // Super-trame incomplète : mise en réserve pour le paquet suivant.
            self.cache.clear();
            self.copy_bits(&mut bits, left);
            self.sframe_cache_size = self.cache.count;
        }
        Ok(size)
    }

    fn parse_packet_header(&mut self, bits: &mut Bits<'_>) -> io::Result<i32> {
        bits.read(4); // Numéro de séquence.
        self.has_residual_lsps = bits.bit();
        let mut superframes = 0i32;
        loop {
            if bits.left() < 6 + i64::from(self.spillover_bitsize) {
                return Err(invalid_data("En-tête de paquet WMA Voice tronqué"));
            }
            let count = bits.read(6) as i32;
            superframes += count;
            if count != 0x3F {
                break;
            }
        }
        self.spillover_nbits = i64::from(bits.read(self.spillover_bitsize));
        if bits.left() < 0 {
            return Err(invalid_data("En-tête de paquet WMA Voice tronqué"));
        }
        Ok(superframes)
    }
}

impl PacketDecoder for WmaVoiceDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Reproduit les appels successifs de la référence sur le paquet ; un paquet vide (fin de
    /// flux) rend la super-trame encore en réserve, s'il y en a une.
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        self.output_len = 0;
        if packet.is_empty() {
            let _ = self.decode_call(&[], true);
            if self.output_len > 0 {
                let _ = self.decode_call(&[], true);
            }
        } else {
            let packet = &packet[..packet.len().min(self.block_align)];
            let mut offset = 0;
            let mut failure = None;
            while offset < packet.len() {
                let rest = &packet[offset..];
                // La référence ne lit un en-tête que sur un paquet entier.
                let new_packet = rest.len() == self.block_align;
                match self.decode_call(rest, new_packet) {
                    Ok(0) => break,
                    Ok(consumed) => offset += consumed.min(rest.len()),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            if let Some(error) = failure
                && self.output_len == 0
            {
                return Err(error);
            }
        }
        Ok(AudioBlock {
            spec: self.spec,
            frames: self.output_len,
            planes: AudioPlanes::Float(&self.planes),
        })
    }

    /// Comme le `flush` de la référence.
    fn reset(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
#[path = "wma_voice_decoder_tests.rs"]
mod tests;
