//! Décodeur WMA v1 (format 0x0160) et v2 (0x0161).
//!
//! Un paquet (`block_align` octets) est une « super-trame » portant une ou plusieurs trames de
//! `frame_len` échantillons ; avec le réservoir de bits, une trame peut commencer dans la
//! super-trame précédente. Une trame se découpe en blocs MDCT de tailles variables (128 à 2048)
//! fenêtrés par des demi-sinus. Spectre : exposants par bandes (VLC différentiels ou LSP),
//! gain global, coefficients en course/niveau (VLC), bandes hautes remplacées par du bruit
//! de puissance codée, stéréo milieu/côté.
//!
//! Le comportement de référence est celui du décodeur de FFmpeg (aucune spécification publique) :
//! sortie retardée de deux trames, retard retiré par `WmaDecoder`, et dernière trame rendue par
//! un paquet vide en fin de flux.

use super::wma_tables::*;
use super::wma_vlc::Vlc;
use crate::decoder::aac::{DctBuffers, Imdct};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{
    AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data, unsupported,
};
use crate::source::format::asf::AsfAudioStream;
use std::f64::consts::PI;
use std::io;
use std::sync::OnceLock;

const BLOCK_MIN_BITS: u32 = 7;
const BLOCK_SIZES: usize = 5;
const BLOCK_MAX_SIZE: usize = 2048;
const HIGH_BAND_MAX: usize = 25;
const NOISE_TABLE_SIZE: usize = 8192;
const MAX_SUPERFRAME: usize = 32768;
const LSP_POW_BITS: u32 = 7;
/// Trames par super-trame au plus (compteur sur 4 bits).
const MAX_FRAMES: usize = 15;

/// Table de coefficients : codes, course et niveau de chaque symbole (0 : échappement, 1 : fin).
struct CoefTable {
    vlc: Vlc,
    run: Vec<u16>,
    level: Vec<f32>,
}

fn coef_tables() -> &'static [CoefTable; 6] {
    static TABLES: OnceLock<[CoefTable; 6]> = OnceLock::new();
    TABLES.get_or_init(|| {
        let build = |codes: &[u32], bits: &[u8], levels: &[u16]| {
            let count = codes.len();
            let (mut run, mut level) = (vec![0u16; count], vec![0f32; count]);
            let mut symbol = 2;
            for (index, &runs) in levels.iter().enumerate() {
                for length in 0..runs {
                    if symbol < count {
                        run[symbol] = length;
                        level[symbol] = (index + 1) as f32;
                    }
                    symbol += 1;
                }
            }
            CoefTable {
                vlc: Vlc::from_codes(codes, bits, 9),
                run,
                level,
            }
        };
        [
            build(&COEF0_CODES, &COEF0_BITS, &COEF0_LEVELS),
            build(&COEF1_CODES, &COEF1_BITS, &COEF1_LEVELS),
            build(&COEF2_CODES, &COEF2_BITS, &COEF2_LEVELS),
            build(&COEF3_CODES, &COEF3_BITS, &COEF3_LEVELS),
            build(&COEF4_CODES, &COEF4_BITS, &COEF4_LEVELS),
            build(&COEF5_CODES, &COEF5_BITS, &COEF5_LEVELS),
        ]
    })
}

fn exponent_vlc() -> &'static Vlc {
    static VLC: OnceLock<Vlc> = OnceLock::new();
    VLC.get_or_init(|| Vlc::from_codes(&SCALEFACTOR_CODES, &SCALEFACTOR_BITS, 8))
}

fn gain_vlc() -> &'static Vlc {
    static VLC: OnceLock<Vlc> = OnceLock::new();
    VLC.get_or_init(|| {
        let entries: Vec<(u32, u8)> = HGAIN_LENGTHS
            .iter()
            .map(|&(symbol, length)| (u32::from(symbol), length))
            .collect();
        Vlc::from_lengths(&entries, 9)
    })
}

/// Lecteur de bits d'une trame : borne en bits (le tampon du réservoir peut finir en cours d'octet).
struct Bits<'a> {
    reader: BitReader<'a>,
    limit: usize,
}

impl Bits<'_> {
    fn left(&self) -> isize {
        self.limit as isize - self.reader.position() as isize
    }

    fn read(&mut self, count: u32) -> io::Result<u32> {
        self.reader.read_bits(count)
    }

    fn bit(&mut self) -> io::Result<bool> {
        self.reader.read_bit()
    }
}

/// log2 entier (0 pour 0), comme `av_log2`.
fn log2(value: u32) -> u32 {
    31u32.saturating_sub(value.max(1).leading_zeros())
}

/// Partie commune aux deux canaux : tables dépendant de la configuration.
struct Layout {
    version: u8,
    channels: usize,
    use_exp_vlc: bool,
    use_bit_reservoir: bool,
    use_variable_block_len: bool,
    use_noise_coding: bool,
    byte_offset_bits: u32,
    frame_len_bits: u32,
    frame_len: usize,
    block_sizes: usize,
    exponent_sizes: [usize; BLOCK_SIZES],
    exponent_bands: [[u16; 25]; BLOCK_SIZES],
    high_band_start: [i32; BLOCK_SIZES],
    coefs_start: usize,
    coefs_end: [usize; BLOCK_SIZES],
    exponent_high_sizes: [usize; BLOCK_SIZES],
    exponent_high_bands: [[usize; HIGH_BAND_MAX]; BLOCK_SIZES],
    /// Tables de coefficients : canal normal, canal « côté » en stéréo M/S.
    coef_tables: [usize; 2],
    noise_mult: f32,
}

impl Layout {
    fn new(stream: &AsfAudioStream) -> io::Result<Self> {
        let version = if stream.format_tag == 0x0160 { 1 } else { 2 };
        let extra = &stream.extra;
        let flags2 = match version {
            1 if extra.len() >= 4 => u16::from_le_bytes([extra[2], extra[3]]),
            2 if extra.len() >= 6 => u16::from_le_bytes([extra[4], extra[5]]),
            _ => 0,
        } as u32;
        let channels = usize::from(stream.channels);
        let rate = stream.sample_rate;
        let bit_rate = u64::from(stream.bytes_per_second) * 8;
        if rate == 0 || rate > 50_000 || !(1..=2).contains(&channels) || bit_rate == 0 {
            return Err(unsupported("Paramètres WMA non pris en charge"));
        }
        let use_exp_vlc = flags2 & 1 != 0;
        let use_bit_reservoir = flags2 & 2 != 0;
        let mut use_variable_block_len = flags2 & 4 != 0;
        if version == 2 && extra.len() >= 8 && u16::from_le_bytes([extra[4], extra[5]]) == 0xD {
            // Fichiers réels mal marqués (FFmpeg, ticket 1503).
            use_variable_block_len = false;
        }
        let frame_len_bits = if rate <= 16_000 {
            9
        } else if rate <= 22_050 || (rate <= 32_000 && version == 1) {
            10
        } else {
            11
        };
        let frame_len = 1usize << frame_len_bits;
        let block_sizes = if use_variable_block_len {
            let mut count = ((flags2 >> 3) & 3) + 1;
            if bit_rate / channels as u64 >= 32_000 {
                count += 2;
            }
            count.min(frame_len_bits - BLOCK_MIN_BITS) as usize + 1
        } else {
            1
        };

        // Débit par échantillon et fréquence haute ; v2 normalise la fréquence.
        let normalized = match (version, rate) {
            (2, 44_100..) => 44_100,
            (2, 22_050..) => 22_050,
            (2, 16_000..) => 16_000,
            (2, 11_025..) => 11_025,
            (2, 8_000..) => 8_000,
            _ => rate,
        };
        let bps = bit_rate as f32 / (channels as u32 * rate) as f32;
        let byte_offset_bits =
            log2((f64::from(bps * frame_len as f32) / 8.0 + 0.5) as i32 as u32) + 2;
        if byte_offset_bits + 3 > 25 {
            return Err(unsupported("Débit WMA trop élevé"));
        }
        let bps1 = if channels == 2 { (f64::from(bps) * 1.6) as f32 } else { bps };
        let (bps, bps1) = (f64::from(bps), f64::from(bps1));
        let mut use_noise_coding = true;
        let mut high_freq = rate as f32 * 0.5;
        let factor = match normalized {
            44_100 if bps1 >= 0.61 => None,
            44_100 => Some(0.4),
            22_050 if bps1 >= 1.16 => None,
            22_050 if bps1 >= 0.72 => Some(0.7),
            22_050 => Some(0.6),
            16_000 if bps > 0.5 => Some(0.5),
            16_000 => Some(0.3),
            11_025 => Some(0.7),
            8_000 if bps <= 0.625 => Some(0.5),
            8_000 if bps > 0.75 => None,
            8_000 => Some(0.65),
            _ if bps >= 0.8 => Some(0.75),
            _ if bps >= 0.6 => Some(0.6),
            _ => Some(0.5),
        };
        match factor {
            Some(factor) => high_freq = (f64::from(high_freq) * factor) as f32,
            None => use_noise_coding = false,
        }

        let mut layout = Self {
            version,
            channels,
            use_exp_vlc,
            use_bit_reservoir,
            use_variable_block_len,
            use_noise_coding,
            byte_offset_bits,
            frame_len_bits,
            frame_len,
            block_sizes,
            exponent_sizes: [0; BLOCK_SIZES],
            exponent_bands: [[0; 25]; BLOCK_SIZES],
            high_band_start: [0; BLOCK_SIZES],
            coefs_start: if version == 1 { 3 } else { 0 },
            coefs_end: [0; BLOCK_SIZES],
            exponent_high_sizes: [0; BLOCK_SIZES],
            exponent_high_bands: [[0; HIGH_BAND_MAX]; BLOCK_SIZES],
            coef_tables: [0; 2],
            noise_mult: if use_exp_vlc { 0.02 } else { 0.04 },
        };
        layout.compute_bands(rate, high_freq);
        let table = if rate >= 32_000 && bps1 < 0.72 {
            0
        } else if rate >= 32_000 && bps1 < 1.16 {
            1
        } else {
            2
        };
        layout.coef_tables = [table * 2, table * 2 + 1];
        Ok(layout)
    }

    /// Bandes d'exposants, de bruit et limites de coefficients pour chaque taille de bloc.
    fn compute_bands(&mut self, rate: u32, high_freq: f32) {
        let rate = i64::from(rate);
        for k in 0..self.block_sizes {
            let block_len = (self.frame_len >> k) as i64;
            if self.version == 1 {
                // Comme FFmpeg, toutes les tailles écrivent la ligne 0.
                let mut previous = 0;
                let mut count = 0;
                for (index, &frequency) in CRITICAL_FREQUENCIES.iter().enumerate() {
                    let position =
                        ((block_len * 2 * i64::from(frequency) + (rate >> 1)) / rate).min(block_len);
                    self.exponent_bands[0][index] = (position - previous) as u16;
                    count = index + 1;
                    if position >= block_len {
                        break;
                    }
                    previous = position;
                }
                self.exponent_sizes[0] = count;
            } else {
                let class = self.frame_len_bits as i64 - BLOCK_MIN_BITS as i64 - k as i64;
                let table = match class {
                    0..=2 if rate >= 44_100 => Some(&EXPONENT_BANDS_44100[class as usize]),
                    0..=2 if rate >= 32_000 => Some(&EXPONENT_BANDS_32000[class as usize]),
                    0..=2 if rate >= 22_050 => Some(&EXPONENT_BANDS_22050[class as usize]),
                    _ => None,
                };
                if let Some(table) = table {
                    let count = usize::from(table[0]).min(24);
                    for index in 0..count {
                        self.exponent_bands[k][index] = u16::from(table[index + 1]);
                    }
                    self.exponent_sizes[k] = count;
                } else {
                    let (mut previous, mut count) = (0, 0);
                    for &frequency in &CRITICAL_FREQUENCIES {
                        let position = (((block_len * 2 * i64::from(frequency) + (rate << 1))
                            / (4 * rate))
                            << 2)
                            .min(block_len);
                        if position > previous {
                            self.exponent_bands[k][count] = (position - previous) as u16;
                            count += 1;
                        }
                        if position >= block_len {
                            break;
                        }
                        previous = position;
                    }
                    self.exponent_sizes[k] = count;
                }
            }
            self.coefs_end[k] = (self.frame_len - self.frame_len * 9 / 100) >> k;
            self.high_band_start[k] =
                (f64::from(block_len as f32 * 2.0 * high_freq / rate as f32) + 0.5) as i32;
            let (mut position, mut count) = (0i64, 0);
            for index in 0..self.exponent_sizes[k] {
                let start = position.max(i64::from(self.high_band_start[k]));
                position += i64::from(self.exponent_bands[k][index]);
                let end = position.min(self.coefs_end[k] as i64);
                if end > start && count < HIGH_BAND_MAX {
                    self.exponent_high_bands[k][count] = (end - start) as usize;
                    count += 1;
                }
            }
            self.exponent_high_sizes[k] = count;
        }
    }
}

/// Approximation de x^-1/4 par exposant et mantisse interpolée (exposants LSP).
struct LspTables {
    cos: Vec<f32>,
    pow_e: [f32; 256],
    pow_m1: [f32; 1 << LSP_POW_BITS],
    pow_m2: [f32; 1 << LSP_POW_BITS],
}

impl LspTables {
    fn new(frame_len: usize) -> Self {
        let delta = (PI / frame_len as f64) as f32;
        let cos = (0..frame_len)
            .map(|index| (2.0 * f64::from(delta * index as f32).cos()) as f32)
            .collect();
        let mut pow_e = [0f32; 256];
        for (index, value) in pow_e.iter_mut().enumerate() {
            *value = (f64::from(index as i32 - 126) * -0.25).exp2() as f32;
        }
        let (mut pow_m1, mut pow_m2) = ([0f32; 1 << LSP_POW_BITS], [0f32; 1 << LSP_POW_BITS]);
        let mut b = 1.0f32;
        for index in (0..1usize << LSP_POW_BITS).rev() {
            let m = (1 << LSP_POW_BITS) + index;
            let a = (m as f32 as f64 * (0.5 / f64::from(1u32 << LSP_POW_BITS))) as f32;
            let a = (1.0 / f64::from(a).sqrt().sqrt()) as f32;
            pow_m1[index] = 2.0 * a - b;
            pow_m2[index] = b - a;
            b = a;
        }
        Self {
            cos,
            pow_e,
            pow_m1,
            pow_m2,
        }
    }

    fn pow_m1_4(&self, x: f32) -> f32 {
        let bits = x.to_bits();
        let e = ((bits >> 23) & 0xFF) as usize;
        let m = ((bits >> (23 - LSP_POW_BITS)) & ((1 << LSP_POW_BITS) - 1)) as usize;
        let t = f32::from_bits(((bits << LSP_POW_BITS) & ((1 << 23) - 1)) | (127 << 23));
        self.pow_e[e] * (self.pow_m1[m] + self.pow_m2[m] * t)
    }
}

/// Correspondance des index de coefficients vers les exposants, décodés pour une autre taille
/// de bloc : `(i << bsize) >> esize`, soit un décalage à gauche ou à droite.
#[derive(Clone, Copy)]
struct Shifts {
    bsize: usize,
    esize: usize,
    up: u32,
    down: u32,
}

impl Shifts {
    fn new(bsize: usize, esize: usize) -> Self {
        Self {
            bsize,
            esize,
            up: bsize.saturating_sub(esize) as u32,
            down: esize.saturating_sub(bsize) as u32,
        }
    }

    /// Exposant du coefficient `index` d'une bande commençant à `base` (0 hors limites).
    fn exponent(self, exponents: &[f32], base: i64, index: i64) -> f32 {
        let position = base + ((index << self.bsize) >> self.esize);
        usize::try_from(position)
            .ok()
            .and_then(|position| exponents.get(position))
            .copied()
            .unwrap_or(0.0)
    }
}

/// Écrit `count` coefficients à partir de `out` : `value(i, exposant)`. Boucle directe quand
/// tout est dans les limites, sinon accès vérifiés un à un (flux abîmés).
#[inline(always)]
fn fill_band(
    coefs: &mut [f32],
    out: &mut usize,
    exponents: &[f32],
    base: i64,
    count: usize,
    shifts: Shifts,
    mut value: impl FnMut(usize, f32) -> f32,
) {
    let start = *out;
    *out += count;
    if count == 0 {
        return;
    }
    let last = base + ((((count - 1) as i64) << shifts.up) >> shifts.down);
    if base >= 0 && (last as usize) < exponents.len() && start + count <= coefs.len() {
        let base = base as usize;
        let target = &mut coefs[start..start + count];
        if shifts.up == 0 && shifts.down == 0 {
            let exponents = &exponents[base..base + count];
            for (index, (slot, &exponent)) in target.iter_mut().zip(exponents).enumerate() {
                *slot = value(index, exponent);
            }
        } else {
            for (index, slot) in target.iter_mut().enumerate() {
                *slot = value(index, exponents[base + ((index << shifts.up) >> shifts.down)]);
            }
        }
        return;
    }
    for index in 0..count {
        let exponent = shifts.exponent(exponents, base, index as i64);
        let result = value(index, exponent);
        if let Some(slot) = coefs.get_mut(start + index) {
            *slot = result;
        }
    }
}

pub(crate) struct WmaV2Decoder {
    layout: Layout,
    spec: AudioSpec,
    block_align: usize,
    pow_table: [f32; 156],
    lsp: Option<LspTables>,
    noise_table: Vec<f32>,
    noise_index: usize,
    windows: Vec<Vec<f32>>,
    imdct: Vec<Imdct>,
    dct: DctBuffers,
    dct_output: Vec<f32>,
    // État des blocs.
    reset_block_lengths: bool,
    block_len_bits: u32,
    next_block_len_bits: u32,
    prev_block_len_bits: u32,
    block_len: usize,
    block_pos: usize,
    ms_stereo: bool,
    channel_coded: [bool; 2],
    exponents_bsize: [usize; 2],
    exponents_initialized: [bool; 2],
    exponents: [Vec<f32>; 2],
    max_exponent: [f32; 2],
    high_band_coded: [[bool; HIGH_BAND_MAX]; 2],
    high_band_values: [[i32; HIGH_BAND_MAX]; 2],
    coefs1: [Vec<f32>; 2],
    coefs: [Vec<f32>; 2],
    output: Vec<f32>,
    frame_out: [Vec<f32>; 2],
    // Réservoir de bits.
    last_superframe: Vec<u8>,
    last_superframe_len: usize,
    last_bitoffset: usize,
    eof_done: bool,
    planes: Vec<Vec<f32>>,
}

impl WmaV2Decoder {
    pub(crate) fn new(stream: &AsfAudioStream) -> io::Result<Self> {
        if stream.block_align == 0 {
            return Err(invalid_data("Taille de paquet WMA nulle"));
        }
        let layout = Layout::new(stream)?;
        let frame_len = layout.frame_len;
        let noise_table = if layout.use_noise_coding {
            let norm = ((1.0 / f64::from(1u32 << 31)) * 3f64.sqrt() * f64::from(layout.noise_mult)) as f32;
            let mut seed: u32 = 1;
            (0..NOISE_TABLE_SIZE)
                .map(|_| {
                    seed = seed.wrapping_mul(314_159).wrapping_add(1);
                    seed as i32 as f32 * norm
                })
                .collect()
        } else {
            vec![0.0; NOISE_TABLE_SIZE]
        };
        let mut pow_table = [0f32; 156];
        for (index, value) in pow_table.iter_mut().enumerate() {
            *value = 10f64.powf((index as f64 - 60.0) / 16.0) as f32;
        }
        let sizes: Vec<usize> = (0..layout.block_sizes).map(|k| frame_len >> k).collect();
        let windows = sizes
            .iter()
            .map(|&length| {
                (0..length)
                    .map(|index| ((index as f64 + 0.5) * (PI / (2.0 * length as f64))) as f32)
                    .map(f32::sin)
                    .collect()
            })
            .collect();
        let imdct = sizes.iter().map(|&length| Imdct::new(length, 1.0 / 32768.0)).collect();
        let channels = layout.channels;
        let lsp = (!layout.use_exp_vlc).then(|| LspTables::new(frame_len));
        if layout.use_exp_vlc {
            exponent_vlc();
        }
        coef_tables();
        let frame_len_bits = layout.frame_len_bits;
        Ok(Self {
            spec: AudioSpec {
                sample_rate: stream.sample_rate,
                channels: stream.channels,
                format: SampleFormat::Float,
            },
            block_align: usize::from(stream.block_align),
            pow_table,
            lsp,
            noise_table,
            noise_index: 0,
            windows,
            imdct,
            dct: DctBuffers::new(frame_len),
            dct_output: vec![0.0; frame_len],
            reset_block_lengths: true,
            block_len_bits: frame_len_bits,
            next_block_len_bits: frame_len_bits,
            prev_block_len_bits: frame_len_bits,
            block_len: frame_len,
            block_pos: 0,
            ms_stereo: false,
            channel_coded: [false; 2],
            exponents_bsize: [0; 2],
            exponents_initialized: [false; 2],
            exponents: [vec![0.0; BLOCK_MAX_SIZE], vec![0.0; BLOCK_MAX_SIZE]],
            max_exponent: [1.0; 2],
            high_band_coded: [[false; HIGH_BAND_MAX]; 2],
            high_band_values: [[0; HIGH_BAND_MAX]; 2],
            coefs1: [vec![0.0; BLOCK_MAX_SIZE], vec![0.0; BLOCK_MAX_SIZE]],
            coefs: [vec![0.0; BLOCK_MAX_SIZE], vec![0.0; BLOCK_MAX_SIZE]],
            output: vec![0.0; 2 * BLOCK_MAX_SIZE],
            frame_out: [vec![0.0; 2 * frame_len], vec![0.0; 2 * frame_len]],
            last_superframe: Vec::with_capacity(MAX_SUPERFRAME + 8),
            last_superframe_len: 0,
            last_bitoffset: 0,
            eof_done: false,
            planes: vec![vec![0.0; MAX_FRAMES * frame_len]; channels],
            layout,
        })
    }

    /// Longueur d'une trame en échantillons.
    pub(crate) fn frame_len(&self) -> usize {
        self.layout.frame_len
    }

    pub(crate) fn uses_bit_reservoir(&self) -> bool {
        self.layout.use_bit_reservoir
    }

    /// Mode comptage (instance dédiée) : trames que `decode` rendrait pour ce paquet, d'après
    /// le seul compteur de la super-trame ; la dernière trame en fin de flux.
    pub(crate) fn count_packet(&mut self, packet: &[u8]) -> u64 {
        if packet.is_empty() {
            let first = !self.eof_done;
            self.eof_done = true;
            return u64::from(first);
        }
        if packet.len() < self.block_align {
            return 0;
        }
        if !self.layout.use_bit_reservoir {
            return 1;
        }
        // Sans réserve (début de flux), la trame à cheval n'est pas décodée.
        let frames = i64::from(packet[0] & 0x0F) - i64::from(self.last_superframe_len == 0);
        if frames < 0 {
            return 0;
        }
        self.last_superframe_len = self.block_align;
        frames as u64
    }

    /// Exposants codés en VLC différentiels, répétés sur chaque bande.
    fn decode_exp_vlc(&mut self, bits: &mut Bits<'_>, channel: usize) -> io::Result<()> {
        let bsize = (self.layout.frame_len_bits - self.block_len_bits) as usize;
        let bands = self.layout.exponent_bands[bsize];
        let block_len = self.block_len;
        let mut position = 0;
        let mut band = 0;
        let mut max_scale = 0.0f32;
        let mut last = 36;
        let exponents = &mut self.exponents[channel];
        // Une bande nulle écrit quatre valeurs (comportement de référence).
        let mut fill = |position: &mut usize, band: &mut usize, value: f32| {
            let size = bands.get(*band).map_or(0, |&size| usize::from(size));
            *band += 1;
            let count = if size == 0 { 4 } else { size };
            let end = (*position + count).min(block_len);
            exponents[*position..end].fill(value);
            *position = end;
        };
        if self.layout.version == 1 {
            last = bits.read(5)? as i32 + 10;
            let value = self.pow_table[(last + 60) as usize];
            max_scale = value;
            fill(&mut position, &mut band, value);
        }
        let vlc = exponent_vlc();
        while position < block_len {
            let code = vlc.decode(&mut bits.reader)? as i32;
            last += code - 60;
            if !(-60..=95).contains(&last) {
                return Err(invalid_data("Exposant WMA hors limites"));
            }
            let value = self.pow_table[(last + 60) as usize];
            max_scale = max_scale.max(value);
            fill(&mut position, &mut band, value);
        }
        self.max_exponent[channel] = max_scale;
        Ok(())
    }

    /// Exposants issus de dix coefficients LSP.
    fn decode_exp_lsp(&mut self, bits: &mut Bits<'_>, channel: usize) -> io::Result<()> {
        let mut lsp = [0f32; 10];
        for (index, value) in lsp.iter_mut().enumerate() {
            let width = if index == 0 || index >= 8 { 3 } else { 4 };
            *value = LSP_CODEBOOK[index][bits.read(width)? as usize];
        }
        let Some(tables) = &self.lsp else {
            return Err(invalid_data("Tables LSP WMA absentes"));
        };
        let mut max = 0.0f32;
        for index in 0..self.block_len {
            let (mut p, mut q) = (0.5f32, 0.5f32);
            let w = tables.cos.get(index).copied().unwrap_or(0.0);
            for j in (1..10).step_by(2) {
                q *= w - lsp[j - 1];
                p *= w - lsp[j];
            }
            p *= p * (2.0 - w);
            q *= q * (2.0 + w);
            let value = tables.pow_m1_4(p + q);
            max = max.max(value);
            self.exponents[channel][index] = value;
        }
        self.max_exponent[channel] = max;
        Ok(())
    }

    /// Coefficients en course/niveau ; `count` coefficients au plus.
    fn decode_run_level(
        &mut self,
        bits: &mut Bits<'_>,
        channel: usize,
        table: &CoefTable,
        count: i32,
        level_bits: u32,
    ) -> io::Result<()> {
        let mask = self.block_len - 1;
        let frame_len_bits = self.layout.frame_len_bits;
        let coefs = &mut self.coefs1[channel][..self.block_len];
        coefs.fill(0.0);
        let mut offset: i32 = 0;
        while offset < count {
            // Chemin rapide : mot court et bit de signe lus dans une même fenêtre.
            let window = bits.reader.peek_bits(32);
            if let Some((code, length)) = table.vlc.lookup(window) {
                let code = code as usize;
                if code > 1 && length < 32 {
                    bits.reader.consume(length + 1)?;
                    offset += i32::from(table.run[code]);
                    let level = table.level[code];
                    let positive = (window >> (31 - length)) & 1 != 0;
                    coefs[offset as usize & mask] = if positive { level } else { -level };
                    offset += 1;
                    continue;
                }
            }
            let code = table.vlc.decode(&mut bits.reader)? as usize;
            if code > 1 {
                offset += i32::from(table.run[code]);
                let level = table.level[code];
                coefs[offset as usize & mask] = if bits.bit()? { level } else { -level };
            } else if code == 1 {
                break;
            } else {
                let level = bits.read(level_bits)? as f32;
                offset += bits.read(frame_len_bits)? as i32;
                coefs[offset as usize & mask] = if bits.bit()? { level } else { -level };
            }
            offset += 1;
        }
        if offset > count {
            return Err(invalid_data("Débordement des coefficients WMA"));
        }
        Ok(())
    }

    /// Décode un bloc ; `true` s'il termine la trame.
    fn decode_block(&mut self, bits: &mut Bits<'_>) -> io::Result<bool> {
        let layout = &self.layout;
        let frame_len_bits = layout.frame_len_bits;
        let channels = layout.channels;
        if layout.use_variable_block_len {
            let width = log2(layout.block_sizes as u32 - 1) + 1;
            let size = |bits: &mut Bits<'_>| -> io::Result<u32> {
                let value = bits.read(width)?;
                if value as usize >= layout.block_sizes {
                    return Err(invalid_data("Taille de bloc WMA invalide"));
                }
                Ok(frame_len_bits - value)
            };
            if self.reset_block_lengths {
                self.reset_block_lengths = false;
                self.prev_block_len_bits = size(bits)?;
                self.block_len_bits = size(bits)?;
            } else {
                self.prev_block_len_bits = self.block_len_bits;
                self.block_len_bits = self.next_block_len_bits;
            }
            self.next_block_len_bits = size(bits)?;
        } else {
            self.next_block_len_bits = frame_len_bits;
            self.prev_block_len_bits = frame_len_bits;
            self.block_len_bits = frame_len_bits;
        }
        if (frame_len_bits - self.block_len_bits) as usize >= layout.block_sizes {
            return Err(invalid_data("Taille de bloc WMA invalide"));
        }
        self.block_len = 1 << self.block_len_bits;
        if self.block_pos + self.block_len > layout.frame_len {
            return Err(invalid_data("Blocs WMA plus longs que la trame"));
        }
        if channels == 2 {
            self.ms_stereo = bits.bit()?;
        }
        let mut any = false;
        for channel in 0..channels {
            self.channel_coded[channel] = bits.bit()?;
            any |= self.channel_coded[channel];
        }
        let bsize = (frame_len_bits - self.block_len_bits) as usize;
        if any {
            self.decode_spectrum(bits, bsize)?;
        }
        self.synthesize(bsize);
        self.block_pos += self.block_len;
        Ok(self.block_pos >= self.layout.frame_len)
    }

    /// Gain, bandes de bruit, exposants et coefficients des canaux codés.
    fn decode_spectrum(&mut self, bits: &mut Bits<'_>, bsize: usize) -> io::Result<()> {
        let channels = self.layout.channels;
        let mut total_gain = 1i32;
        loop {
            if bits.left() < 7 {
                return Err(invalid_data("Gain WMA tronqué"));
            }
            let value = bits.read(7)?;
            total_gain += value as i32;
            if value != 127 {
                break;
            }
        }
        let level_bits = match total_gain {
            ..15 => 13,
            15..32 => 12,
            32..40 => 11,
            40..45 => 10,
            _ => 9,
        };
        let coded_count = (self.layout.coefs_end[bsize] - self.layout.coefs_start) as i32;
        let mut counts = [coded_count; 2];
        let high_count = self.layout.exponent_high_sizes[bsize];
        if self.layout.use_noise_coding {
            for channel in 0..channels {
                if !self.channel_coded[channel] {
                    continue;
                }
                for band in 0..high_count {
                    let coded = bits.bit()?;
                    self.high_band_coded[channel][band] = coded;
                    if coded {
                        counts[channel] -= self.layout.exponent_high_bands[bsize][band] as i32;
                    }
                }
            }
            for channel in 0..channels {
                if !self.channel_coded[channel] {
                    continue;
                }
                let mut value: Option<i32> = None;
                for band in 0..high_count {
                    if self.high_band_coded[channel][band] {
                        let next = match value {
                            None => bits.read(7)? as i32 - 19,
                            Some(value) => value + gain_vlc().decode(&mut bits.reader)? as i32 - 18,
                        };
                        value = Some(next);
                        self.high_band_values[channel][band] = next;
                    }
                }
            }
        }

        // Exposants : réutilisables dans les blocs courts.
        if self.block_len_bits == self.layout.frame_len_bits || bits.bit()? {
            for channel in 0..channels {
                if self.channel_coded[channel] {
                    if self.layout.use_exp_vlc {
                        self.decode_exp_vlc(bits, channel)?;
                    } else {
                        self.decode_exp_lsp(bits, channel)?;
                    }
                    self.exponents_bsize[channel] = bsize;
                    self.exponents_initialized[channel] = true;
                }
            }
        }
        for channel in 0..channels {
            if self.channel_coded[channel] && !self.exponents_initialized[channel] {
                return Err(invalid_data("Exposants WMA absents"));
            }
        }

        let tables = coef_tables();
        for channel in 0..channels {
            if self.channel_coded[channel] {
                // Table propre au canal « côté » en stéréo M/S.
                let index = self.layout.coef_tables[usize::from(channel == 1 && self.ms_stereo)];
                self.decode_run_level(bits, channel, &tables[index], counts[channel], level_bits)?;
            }
            if self.layout.version == 1 && channels >= 2 {
                bits.reader.align_to_byte();
            }
        }

        let half = (self.block_len / 2) as f32;
        let mut mdct_norm = (1.0 / f64::from(half)) as f32;
        if self.layout.version == 1 {
            mdct_norm = (f64::from(mdct_norm) * f64::from(half).sqrt()) as f32;
        }
        for channel in 0..channels {
            if self.channel_coded[channel] {
                self.reconstruct(channel, bsize, total_gain, mdct_norm, counts[channel]);
            }
        }
        if self.ms_stereo && self.channel_coded[1] {
            if !self.channel_coded[0] {
                self.coefs[0][..self.block_len].fill(0.0);
                self.channel_coded[0] = true;
            }
            let (mid, side) = self.coefs.split_at_mut(1);
            for (m, s) in mid[0][..self.block_len].iter_mut().zip(&mut side[0][..self.block_len]) {
                let (a, b) = (*m, *s);
                *m = a + b;
                *s = a - b;
            }
        }
        Ok(())
    }

    /// Coefficients MDCT d'un canal : niveaux × exposants × gain, bruit dans les bandes hautes.
    fn reconstruct(&mut self, channel: usize, bsize: usize, total_gain: i32, mdct_norm: f32, count: i32) {
        let layout = &self.layout;
        let esize = self.exponents_bsize[channel];
        let exponents = &self.exponents[channel][..];
        let max_exponent = self.max_exponent[channel];
        let mut mult = (10f64.powf(f64::from(total_gain) * 0.05) / f64::from(max_exponent)) as f32;
        mult *= mdct_norm;
        let block_len = self.block_len;
        let coefs1 = &self.coefs1[channel][..];
        let coefs = &mut self.coefs[channel][..];
        let shifts = Shifts::new(bsize, esize);
        let mut out = 0usize;
        if !layout.use_noise_coding {
            fill_band(coefs, &mut out, exponents, 0, layout.coefs_start, shifts, |_, _| 0.0);
            let count = count.max(0) as usize;
            fill_band(coefs, &mut out, exponents, 0, count, shifts, |index, exponent| {
                coefs1[index] * exponent * mult
            });
            let rest = block_len.saturating_sub(layout.coefs_end[bsize]);
            fill_band(coefs, &mut out, exponents, 0, rest, shifts, |_, _| 0.0);
            return;
        }
        let noise = &self.noise_table[..NOISE_TABLE_SIZE];
        let mut noise_index = self.noise_index;
        let mut next_noise = || {
            let value = noise[noise_index & (NOISE_TABLE_SIZE - 1)];
            noise_index = (noise_index + 1) & (NOISE_TABLE_SIZE - 1);
            value
        };
        fill_band(coefs, &mut out, exponents, 0, layout.coefs_start, shifts, |_, exponent| {
            next_noise() * exponent * mult
        });
        let high_count = layout.exponent_high_sizes[bsize];
        let high_start = i64::from(layout.high_band_start[bsize]);
        // Puissance des bandes hautes codées en bruit.
        let mut power = [0f32; HIGH_BAND_MAX];
        let mut last_band = 0;
        let mut base = (high_start << bsize) >> esize;
        for band in 0..high_count {
            let size = layout.exponent_high_bands[bsize][band];
            if self.high_band_coded[channel][band] {
                let mut energy = 0.0f32;
                for index in 0..size {
                    let value = shifts.exponent(exponents, base, index as i64);
                    energy += value * value;
                }
                power[band] = energy / size as f32;
                last_band = band;
            }
            base += (size as i64) << bsize >> esize;
        }
        // Bandes principales puis bandes hautes.
        base = (layout.coefs_start as i64) << bsize >> esize;
        let mut coded = 0usize;
        for band in -1..high_count as i64 {
            let size = if band < 0 {
                high_start - layout.coefs_start as i64
            } else {
                layout.exponent_high_bands[bsize][band as usize] as i64
            };
            let count = size.max(0) as usize;
            if band >= 0 && self.high_band_coded[channel][band as usize] {
                let band = band as usize;
                let mut mult1 = f64::from(power[band] / power[last_band]).sqrt() as f32;
                mult1 = (f64::from(mult1)
                    * 10f64.powf(f64::from(self.high_band_values[channel][band]) * 0.05))
                    as f32;
                mult1 /= max_exponent * layout.noise_mult;
                mult1 *= mdct_norm;
                fill_band(coefs, &mut out, exponents, base, count, shifts, |_, exponent| {
                    next_noise() * exponent * mult1
                });
            } else {
                let levels = coefs1.get(coded..).unwrap_or(&[]);
                fill_band(coefs, &mut out, exponents, base, count, shifts, |index, exponent| {
                    let level = levels.get(index).copied().unwrap_or(0.0);
                    (level + next_noise()) * exponent * mult
                });
                coded += count;
            }
            base += (size << bsize) >> esize;
        }
        // Fréquences très hautes : bruit à l'exposant de la dernière position.
        let mult1 = mult * shifts.exponent(exponents, base, -1);
        let rest = block_len.saturating_sub(layout.coefs_end[bsize]);
        fill_band(coefs, &mut out, exponents, 0, rest, shifts, |_, _| next_noise() * mult1);
        self.noise_index = noise_index;
    }

    /// IMDCT, fenêtrage et recouvrement-addition dans la trame de sortie.
    fn synthesize(&mut self, bsize: usize) {
        let block_len = self.block_len;
        let half = block_len / 2;
        let frame_len = self.layout.frame_len;
        for channel in 0..self.layout.channels {
            if self.channel_coded[channel] {
                let imdct = &self.imdct[bsize];
                imdct.dct4(&self.coefs[channel][..block_len], &mut self.dct_output[..block_len], &mut self.dct);
                // Dépliage de la DCT-IV en 2N points, au signe de la référence :
                // -u[h + n], puis u[3h - 1 - n], puis u[n - 3h].
                let u = &self.dct_output[..block_len];
                let (first, rest) = self.output[..2 * block_len].split_at_mut(half);
                let (middle, last) = rest.split_at_mut(2 * half);
                for (out, &value) in first.iter_mut().zip(&u[half..]) {
                    *out = -value;
                }
                for (out, &value) in middle.iter_mut().zip(u.iter().rev()) {
                    *out = value;
                }
                for (out, &value) in last.iter_mut().zip(&u[..half]) {
                    *out = value;
                }
            } else if !(self.ms_stereo && channel == 1) {
                self.output.fill(0.0);
            }
            let index = frame_len / 2 + self.block_pos - half;
            self.window(channel, index);
        }
    }

    fn window(&mut self, channel: usize, index: usize) {
        let frame_len_bits = self.layout.frame_len_bits;
        let block_len = self.block_len;
        let input = &self.output;
        let out = &mut self.frame_out[channel][index..];
        // Partie gauche : montée de la fenêtre ajoutée à la fin du bloc précédent.
        let (length, n) = if self.block_len_bits <= self.prev_block_len_bits {
            (block_len, 0)
        } else {
            let length = 1usize << self.prev_block_len_bits;
            (length, (block_len - length) / 2)
        };
        let window = &self.windows[(frame_len_bits - length.trailing_zeros()) as usize][..length];
        let range = n..n + length;
        for ((out, &value), &weight) in out[range.clone()].iter_mut().zip(&input[range]).zip(window) {
            *out += value * weight;
        }
        if n > 0 {
            out[n + length..n + length + n].copy_from_slice(&input[n + length..n + length + n]);
        }
        // Partie droite : descente de la fenêtre, écrite telle quelle.
        let out = &mut out[block_len..2 * block_len];
        let input = &input[block_len..2 * block_len];
        let (length, n) = if self.block_len_bits <= self.next_block_len_bits {
            (block_len, 0)
        } else {
            let length = 1usize << self.next_block_len_bits;
            (length, (block_len - length) / 2)
        };
        let window = &self.windows[(frame_len_bits - length.trailing_zeros()) as usize][..length];
        out[..n].copy_from_slice(&input[..n]);
        let range = n..n + length;
        for ((out, &value), &weight) in out[range.clone()].iter_mut().zip(&input[range]).zip(window.iter().rev()) {
            *out = value * weight;
        }
        out[n + length..].fill(0.0);
    }

    /// Décode une trame entière vers `planes[..][offset..offset + frame_len]`.
    fn decode_frame(&mut self, bits: &mut Bits<'_>, offset: usize) -> io::Result<()> {
        self.block_pos = 0;
        while !self.decode_block(bits)? {}
        let frame_len = self.layout.frame_len;
        for channel in 0..self.layout.channels {
            let frame = &mut self.frame_out[channel];
            self.planes[channel][offset..offset + frame_len].copy_from_slice(&frame[..frame_len]);
            frame.copy_within(frame_len..2 * frame_len, 0);
        }
        Ok(())
    }

    /// Super-trame : rend le nombre de trames produites.
    fn decode_superframe(&mut self, packet: &[u8]) -> io::Result<usize> {
        let packet = &packet[..self.block_align];
        let size = packet.len();
        if !self.layout.use_bit_reservoir {
            let mut bits = Bits {
                reader: BitReader::new(packet),
                limit: size * 8,
            };
            self.decode_frame(&mut bits, 0)?;
            return Ok(1);
        }
        let mut bits = Bits {
            reader: BitReader::new(packet),
            limit: size * 8,
        };
        bits.read(4)?; // Index de super-trame.
        let frames = bits.read(4)? as i32 - i32::from(self.last_superframe_len == 0);
        if frames <= 0 {
            if frames < 0 || bits.left() <= 8 {
                return Err(invalid_data("Super-trame WMA sans trame"));
            }
            // Super-trame entièrement dans une trame : tout est mis en réserve.
            if self.last_superframe_len + size - 1 > MAX_SUPERFRAME {
                self.last_superframe_len = 0;
                return Err(invalid_data("Réservoir WMA trop grand"));
            }
            self.last_superframe.truncate(self.last_superframe_len);
            self.last_superframe.extend_from_slice(&packet[1..]);
            self.last_superframe_len += size - 1;
            return Ok(0);
        }
        let frames = frames as usize;
        let bit_offset = bits.read(self.layout.byte_offset_bits + 3)? as usize;
        if bit_offset as isize > bits.left() {
            self.last_superframe_len = 0;
            return Err(invalid_data("Position de trame WMA invalide"));
        }
        let mut done = 0;
        if self.last_superframe_len > 0 {
            // Fin de la trame commencée dans la super-trame précédente.
            if self.last_superframe_len + bit_offset.div_ceil(8) > MAX_SUPERFRAME {
                self.last_superframe_len = 0;
                return Err(invalid_data("Réservoir WMA trop grand"));
            }
            self.last_superframe.truncate(self.last_superframe_len);
            let mut remaining = bit_offset;
            while remaining > 7 {
                self.last_superframe.push(bits.read(8)? as u8);
                remaining -= 8;
            }
            if remaining > 0 {
                self.last_superframe.push((bits.read(remaining as u32)? << (8 - remaining)) as u8);
            }
            // Octets de garde : un débordement lit des zéros, comme la référence.
            self.last_superframe.extend_from_slice(&[0; 8]);
            let reservoir = std::mem::take(&mut self.last_superframe);
            let mut frame_bits = Bits {
                reader: BitReader::new(&reservoir),
                limit: self.last_superframe_len * 8 + bit_offset,
            };
            let result = frame_bits
                .reader
                .skip_bits(self.last_bitoffset)
                .and_then(|_| self.decode_frame(&mut frame_bits, 0));
            self.last_superframe = reservoir;
            if let Err(error) = result {
                self.last_superframe_len = 0;
                return Err(error);
            }
            done = 1;
        }
        let start = bit_offset + 4 + 4 + self.layout.byte_offset_bits as usize + 3;
        if start >= MAX_SUPERFRAME * 8 || start > size * 8 {
            return Err(invalid_data("Position de trame WMA invalide"));
        }
        let mut bits = Bits {
            reader: BitReader::new(packet),
            limit: size * 8,
        };
        bits.reader.skip_bits(start)?;
        self.reset_block_lengths = true;
        let count = frames - done;
        for index in 0..count {
            if let Err(error) = self.decode_frame(&mut bits, (done + index) * self.layout.frame_len) {
                self.last_superframe_len = 0;
                return Err(error);
            }
        }
        // La fin de la super-trame (début de la trame suivante) passe en réserve.
        let position = bits.reader.position();
        self.last_bitoffset = position & 7;
        let byte = position >> 3;
        if byte > size {
            self.last_superframe_len = 0;
            return Err(invalid_data("Trame WMA hors de la super-trame"));
        }
        self.last_superframe.clear();
        self.last_superframe.extend_from_slice(&packet[byte..]);
        self.last_superframe_len = size - byte;
        Ok(frames)
    }

    pub(crate) fn planes(&self) -> AudioPlanes<'_> {
        AudioPlanes::Float(&self.planes)
    }

    fn block(&self, frames: usize) -> AudioBlock<'_> {
        AudioBlock {
            spec: self.spec,
            frames,
            planes: AudioPlanes::Float(&self.planes),
        }
    }
}

impl PacketDecoder for WmaV2Decoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Un paquet vide signale la fin du flux : la dernière trame en attente est rendue.
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        if packet.is_empty() {
            if self.eof_done {
                return Ok(self.block(0));
            }
            self.eof_done = true;
            self.last_superframe_len = 0;
            let frame_len = self.layout.frame_len;
            for channel in 0..self.layout.channels {
                self.planes[channel][..frame_len].copy_from_slice(&self.frame_out[channel][..frame_len]);
            }
            return Ok(self.block(frame_len));
        }
        if packet.len() < self.block_align {
            return Err(invalid_data("Paquet WMA trop court"));
        }
        let frames = self.decode_superframe(packet)?;
        Ok(self.block(frames * self.layout.frame_len))
    }

    fn reset(&mut self) {
        self.last_bitoffset = 0;
        self.last_superframe_len = 0;
        self.eof_done = false;
    }
}
