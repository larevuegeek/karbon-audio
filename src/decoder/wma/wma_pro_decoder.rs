//! Décodeur WMA Pro (format 0x0162).
//!
//! Un paquet (`block_align` octets) commence par un numéro de séquence et le nombre de bits
//! qui terminent la trame commencée dans le paquet précédent ; suivent des trames entières,
//! la dernière pouvant déborder sur le paquet suivant (réservoir de bits). Une trame découpe
//! chaque canal en sous-trames MDCT (64 à 8192 échantillons) ; chaque sous-trame porte une
//! transformation inter-canaux (matrices de décorrélation), un pas de quantification, des
//! facteurs d'échelle par bandes (DPCM ou course/niveau rééchantillonnés) et des coefficients
//! codés en vecteurs puis en course/niveau. La synthèse fait une demi-IMDCT puis un
//! recouvrement fenêtré par des demi-sinus.
//!
//! Le comportement de référence est celui du décodeur de FFmpeg (aucune spécification
//! publique) : la première trame après l'ouverture ou un `reset` n'est pas rendue, les
//! découpes de début et de fin annoncées par le flux sont appliquées, et rien n'est rendu en
//! fin de flux.

use super::wma_pro_tables::*;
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

const MAX_CHANNELS: usize = 8;
const MAX_SUBFRAMES: usize = 32;
const MAX_BANDS: usize = 29;
const MAX_FRAMESIZE: usize = 32768;
const BLOCK_MIN_BITS: u32 = 6;
const BLOCK_MAX_BITS: u32 = 13;
const BLOCK_SIZES: usize = (BLOCK_MAX_BITS - BLOCK_MIN_BITS + 1) as usize;
/// Octets nuls après les données du réservoir : un léger débordement lit des zéros.
const PADDING: usize = 8;
/// Symbole d'échappement de la table des valeurs isolées.
const VEC1_ESCAPE: u32 = 100;

/// Tables de codes partagées par tous les décodeurs.
struct Codes {
    scale: Vlc,
    scale_rl: Vlc,
    coef: [Vlc; 2],
    vec4: Vlc,
    vec2: Vlc,
    vec1: Vlc,
    /// sin(i·π/64), i = 0..32 (matrices de décorrélation).
    sin64: [f32; 33],
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        let zip = |symbols: &[u16], lengths: &[u8]| -> Vec<(u32, u8)> {
            symbols.iter().zip(lengths).map(|(&s, &l)| (u32::from(s), l)).collect()
        };
        let mut sin64 = [0f32; 33];
        for (index, value) in sin64.iter_mut().enumerate() {
            *value = (index as f64 * PI / 64.0).sin() as f32;
        }
        Codes {
            scale: Vlc::from_lengths(&SCALE_LENGTHS, 8),
            scale_rl: Vlc::from_lengths(&SCALE_RL_LENGTHS, 9),
            coef: [
                Vlc::from_lengths(&zip(&COEF0_SYMS, &COEF0_LENS), 9),
                Vlc::from_lengths(&COEF1_LENGTHS, 9),
            ],
            vec4: Vlc::from_lengths(&zip(&VEC4_SYMS, &VEC4_LENS), 9),
            vec2: Vlc::from_lengths(&VEC2_LENGTHS, 9),
            vec1: Vlc::from_lengths(&VEC1_LENGTHS, 9),
            sin64,
        }
    })
}

/// 10^(e/20) pour les exposants de quantification usuels (e de -1024 à 1023).
fn quant_scale(exponent: i32) -> f32 {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        (-1024..1024).map(|e| 10f64.powf(f64::from(e) / 20.0) as f32).collect()
    });
    match usize::try_from(exponent + 1024) {
        Ok(index) if index < table.len() => table[index],
        _ => 10f64.powf(f64::from(exponent) / 20.0) as f32,
    }
}

/// log2 entier (0 pour 0), comme `av_log2`.
fn log2(value: u32) -> u32 {
    31u32.saturating_sub(value.max(1).leading_zeros())
}

/// Lit `count` bits (0 à 32) à la position `position` d'une tranche ; zéros au-delà.
fn bits_at(data: &[u8], position: usize, count: u32) -> u32 {
    if count == 0 {
        return 0;
    }
    let byte = position / 8;
    let mut word = [0u8; 8];
    for (index, slot) in word.iter_mut().enumerate() {
        *slot = data.get(byte + index).copied().unwrap_or(0);
    }
    let value = u64::from_be_bytes(word) << (position % 8);
    (value >> (64 - count)) as u32
}

/// Lecteur de la trame courante dans le réservoir : position absolue = `base` + lecteur.
struct FrameBits<'a> {
    reader: BitReader<'a>,
    base: usize,
}

impl<'a> FrameBits<'a> {
    fn at(data: &'a [u8], position: usize) -> io::Result<Self> {
        let base = (position & !7).min(data.len() * 8);
        let mut reader = BitReader::new(&data[base / 8..]);
        reader.skip_bits(position - base)?;
        Ok(Self { reader, base })
    }

    fn position(&self) -> usize {
        self.base + self.reader.position()
    }

    fn read(&mut self, count: u32) -> io::Result<u32> {
        self.reader.read_bits(count)
    }

    fn bit(&mut self) -> io::Result<bool> {
        self.reader.read_bit()
    }

    fn skip(&mut self, count: usize) -> io::Result<()> {
        self.reader.skip_bits(count)
    }

    /// Valeur non compressée sur 8, 16, 24 ou 31 bits (`ff_wma_get_large_val`).
    fn large(&mut self) -> io::Result<u32> {
        let mut width = 8;
        if self.bit()? {
            width += 8;
            if self.bit()? {
                width += 8;
                if self.bit()? {
                    width += 7;
                }
            }
        }
        self.read(width)
    }
}

#[derive(Clone)]
struct Channel {
    prev_block_len: usize,
    transmit_coefs: bool,
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES + 1],
    cur_subframe: usize,
    decoded_samples: usize,
    grouped: bool,
    quant_step: i32,
    reuse_sf: bool,
    scale_factor_step: i32,
    max_scale_factor: i32,
    saved_scale_factors: [[i32; MAX_BANDS]; 2],
    scale_factor_idx: usize,
    /// Tampon de `saved_scale_factors` utilisé par la sous-trame courante.
    scale_factors: usize,
    table_idx: usize,
    /// Position des coefficients de la sous-trame courante dans `out`.
    coeffs: usize,
    num_vec_coeffs: usize,
    /// Sortie : trame courante, plus la demi-sous-trame en attente de recouvrement.
    out: Vec<f32>,
}

#[derive(Clone, Copy)]
struct Group {
    num_channels: usize,
    transform: bool,
    transform_band: [bool; MAX_BANDS],
    matrix: [f32; MAX_CHANNELS * MAX_CHANNELS],
    channels: [usize; MAX_CHANNELS],
}

impl Default for Group {
    fn default() -> Self {
        Self {
            num_channels: 0,
            transform: false,
            transform_band: [false; MAX_BANDS],
            matrix: [0.0; MAX_CHANNELS * MAX_CHANNELS],
            channels: [0; MAX_CHANNELS],
        }
    }
}

pub(crate) struct WmaProDecoder {
    spec: AudioSpec,
    block_align: usize,
    nb_channels: usize,
    bits_per_sample: u32,
    len_prefix: bool,
    dynamic_range_compression: bool,
    samples_per_frame: usize,
    log2_frame_size: u32,
    max_num_subframes: usize,
    subframe_len_bits: u32,
    max_subframe_len_bit: bool,
    min_samples_per_subframe: usize,
    num_sfb: [usize; BLOCK_SIZES],
    sfb_offsets: [[usize; MAX_BANDS + 1]; BLOCK_SIZES],
    sf_offsets: [[[usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES],
    /// IMDCT et fenêtres par taille (index : log2(taille) - 6).
    imdct: Vec<Option<Imdct>>,
    windows: Vec<Vec<f32>>,
    dct: DctBuffers,
    tmp: Vec<f32>,
    dct_output: Vec<f32>,
    /// Copie des bandes d'un groupe de canaux pendant la décorrélation.
    scratch: Vec<f32>,

    // Paquets et réservoir de bits.
    frame_data: Vec<u8>,
    put_position: usize,
    num_saved_bits: usize,
    frame_offset: usize,
    frame_position: usize,
    packet_sequence_number: u32,
    packet_loss: bool,
    packet_done: bool,
    skip_frame: bool,
    trim_start: usize,
    trim_end: usize,

    // Sous-trame courante.
    subframe_len: usize,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; MAX_CHANNELS],
    num_bands: usize,
    table_idx: usize,
    esc_len: u32,
    transmit_num_vec_coeffs: bool,
    parsed_all_subframes: bool,
    num_chgroups: usize,
    chgroups: [Group; MAX_CHANNELS],
    channels: Vec<Channel>,

    planes: Vec<Vec<f32>>,
    /// Échantillons déjà rendus pour le paquet en cours.
    output_len: usize,
}

impl WmaProDecoder {
    pub(crate) fn new(stream: &AsfAudioStream) -> io::Result<Self> {
        let extra = &stream.extra;
        if stream.block_align == 0 {
            return Err(invalid_data("Taille de paquet WMA Pro nulle"));
        }
        if extra.len() < 18 {
            return Err(unsupported("Configuration WMA Pro absente"));
        }
        let le16 = |at: usize| u32::from(u16::from_le_bytes([extra[at], extra[at + 1]]));
        let bits_per_sample = le16(0);
        let channel_mask = u32::from_le_bytes([extra[2], extra[3], extra[4], extra[5]]);
        let decode_flags = le16(14);
        let nb_channels = if channel_mask != 0 {
            channel_mask.count_ones() as usize
        } else {
            usize::from(stream.channels)
        };
        if !(1..=32).contains(&bits_per_sample) {
            return Err(unsupported("Profondeur WMA Pro non prise en charge"));
        }
        let log2_frame_size = log2(u32::from(stream.block_align)) + 4;
        if log2_frame_size > 25 {
            return Err(unsupported("Paquets WMA Pro trop grands"));
        }
        let rate = stream.sample_rate;
        if rate == 0 {
            return Err(invalid_data("Fréquence WMA Pro nulle"));
        }
        let mut frame_len_bits: i32 = if rate <= 16_000 {
            9
        } else if rate <= 22_050 {
            10
        } else if rate <= 48_000 {
            11
        } else if rate <= 96_000 {
            12
        } else {
            13
        };
        match decode_flags & 6 {
            2 => frame_len_bits += 1,
            4 => frame_len_bits -= 1,
            6 => frame_len_bits -= 2,
            _ => {}
        }
        if frame_len_bits > BLOCK_MAX_BITS as i32 {
            return Err(unsupported("Trames WMA Pro trop longues"));
        }
        let samples_per_frame = 1usize << frame_len_bits;
        let log2_max_num_subframes = (decode_flags & 0x38) >> 3;
        let max_num_subframes = 1usize << log2_max_num_subframes;
        let min_samples_per_subframe = samples_per_frame / max_num_subframes;
        if max_num_subframes > MAX_SUBFRAMES || min_samples_per_subframe < 1 << BLOCK_MIN_BITS {
            return Err(invalid_data("Découpage WMA Pro invalide"));
        }
        if nb_channels == 0 || nb_channels > MAX_CHANNELS || nb_channels > usize::from(stream.channels) {
            return Err(unsupported("Nombre de canaux WMA Pro non pris en charge"));
        }

        // Bandes de facteurs d'échelle pour chaque taille de sous-trame possible.
        let block_sizes = log2_max_num_subframes as usize + 1;
        let mut num_sfb = [0usize; BLOCK_SIZES];
        let mut sfb_offsets = [[0usize; MAX_BANDS + 1]; BLOCK_SIZES];
        for size in 0..block_sizes {
            let subframe_len = samples_per_frame >> size;
            let offsets = &mut sfb_offsets[size];
            let mut band = 1;
            for &frequency in CRITICAL_FREQUENCIES.iter().take(MAX_BANDS - 1) {
                if offsets[band - 1] >= subframe_len {
                    break;
                }
                let offset =
                    ((subframe_len as u64 * 2 * u64::from(frequency) / u64::from(rate) + 2) & !3) as usize;
                if offset > offsets[band - 1] {
                    offsets[band] = offset;
                    band += 1;
                }
                if offset >= subframe_len {
                    break;
                }
            }
            offsets[band - 1] = subframe_len;
            num_sfb[size] = band - 1;
            if num_sfb[size] == 0 {
                return Err(invalid_data("Bandes WMA Pro invalides"));
            }
        }
        // Correspondance des bandes entre tailles (facteurs d'échelle partagés).
        let mut sf_offsets = [[[0usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES];
        for size in 0..block_sizes {
            for band in 0..num_sfb[size] {
                let offset = ((sfb_offsets[size][band] + sfb_offsets[size][band + 1] - 1) << size) >> 1;
                for other in 0..block_sizes {
                    let mut v = 0;
                    while v + 1 < MAX_BANDS && sfb_offsets[other][v + 1] << other < offset {
                        v += 1;
                    }
                    sf_offsets[size][other][band] = v;
                }
            }
        }

        let mut imdct = Vec::with_capacity(BLOCK_SIZES);
        let mut windows = Vec::with_capacity(BLOCK_SIZES);
        for index in 0..BLOCK_SIZES {
            let length = 1usize << (BLOCK_MIN_BITS as usize + index);
            let used = length >= min_samples_per_subframe && length <= samples_per_frame;
            let scale = 1.0 / (length / 2) as f64 / (1u64 << (bits_per_sample - 1)) as f64;
            imdct.push(used.then(|| Imdct::new(length, f64::from(scale as f32))));
            windows.push(if used {
                (0..length)
                    .map(|i| ((i as f64 + 0.5) * (PI / (2.0 * length as f64))) as f32)
                    .map(f32::sin)
                    .collect()
            } else {
                Vec::new()
            });
        }
        codes();

        let channel = Channel {
            prev_block_len: samples_per_frame,
            transmit_coefs: false,
            num_subframes: 0,
            subframe_len: [0; MAX_SUBFRAMES + 1],
            cur_subframe: 0,
            decoded_samples: 0,
            grouped: false,
            quant_step: 0,
            reuse_sf: false,
            scale_factor_step: 0,
            max_scale_factor: 0,
            saved_scale_factors: [[0; MAX_BANDS]; 2],
            scale_factor_idx: 0,
            scale_factors: 0,
            table_idx: 0,
            coeffs: 0,
            num_vec_coeffs: 0,
            out: vec![0.0; samples_per_frame + samples_per_frame / 2],
        };
        Ok(Self {
            spec: AudioSpec {
                sample_rate: rate,
                channels: nb_channels as u16,
                format: SampleFormat::Float,
            },
            block_align: usize::from(stream.block_align),
            nb_channels,
            bits_per_sample,
            len_prefix: decode_flags & 0x40 != 0,
            dynamic_range_compression: decode_flags & 0x80 != 0,
            samples_per_frame,
            log2_frame_size,
            max_num_subframes,
            subframe_len_bits: log2(log2_max_num_subframes) + 1,
            max_subframe_len_bit: max_num_subframes == 16 || max_num_subframes == 4,
            min_samples_per_subframe,
            num_sfb,
            sfb_offsets,
            sf_offsets,
            imdct,
            windows,
            dct: DctBuffers::new(samples_per_frame),
            tmp: vec![0.0; samples_per_frame],
            dct_output: vec![0.0; samples_per_frame],
            scratch: vec![0.0; MAX_CHANNELS * samples_per_frame],
            frame_data: vec![0; MAX_FRAMESIZE + PADDING],
            put_position: 0,
            num_saved_bits: 0,
            frame_offset: 0,
            frame_position: 0,
            packet_sequence_number: 0,
            packet_loss: true,
            packet_done: false,
            skip_frame: true,
            trim_start: 0,
            trim_end: 0,
            subframe_len: 0,
            channels_for_cur_subframe: 0,
            channel_indexes: [0; MAX_CHANNELS],
            num_bands: 0,
            table_idx: 0,
            esc_len: 0,
            transmit_num_vec_coeffs: false,
            parsed_all_subframes: false,
            num_chgroups: 0,
            chgroups: [Group::default(); MAX_CHANNELS],
            channels: vec![channel; nb_channels],
            planes: vec![vec![0.0; 4 * samples_per_frame]; nb_channels],
            output_len: 0,
        })
    }

    pub(crate) fn samples_per_frame(&self) -> usize {
        self.samples_per_frame
    }

    /// Trames qu'un décodage continu tire du paquet, lues dans les seuls champs de longueur
    /// (flux à préfixe de longueur) : la trame terminée ici puis les trames entières jusqu'à
    /// la dernière annoncée. Les découpes de début et de fin de flux ne sont pas comptées.
    pub(crate) fn packet_frames(&self, packet: &[u8]) -> Option<u64> {
        if !self.len_prefix || packet.len() < self.block_align {
            return None;
        }
        let total = self.block_align * 8;
        let width = self.log2_frame_size as usize;
        let mut position = 6 + width;
        let previous = bits_at(packet, 6, self.log2_frame_size) as usize;
        let mut frames = 0;
        if previous > 0 {
            frames += 1;
            if previous >= total - position {
                return Some(frames);
            }
            position += previous;
        }
        loop {
            let remaining = total - position;
            if remaining <= width {
                break;
            }
            let size = bits_at(packet, position, self.log2_frame_size) as usize;
            if size == 0 || size > remaining {
                break;
            }
            frames += 1;
            let more = bits_at(packet, position + size - 1, 1);
            position += size;
            if more == 0 {
                break;
            }
        }
        Some(frames)
    }

    /// Mode comptage (instance dédiée) : trames que `decode` rendrait pour ce paquet. Après une
    /// perte (début de flux), la trame à cheval n'est pas décodée et la première trame n'est
    /// pas rendue. Les découpes de fin de flux ne sont pas comptées.
    pub(crate) fn count_packet(&mut self, packet: &[u8]) -> Option<u64> {
        if packet.is_empty() || (self.len_prefix && packet.len() < self.block_align) {
            // Fin de flux, ou paquet trop court refusé par `decode`.
            return Some(0);
        }
        let mut frames = self.packet_frames(packet)?;
        if self.packet_loss && bits_at(packet, 6, self.log2_frame_size) > 0 {
            frames = frames.saturating_sub(1);
        }
        self.packet_loss = false;
        if self.skip_frame && frames > 0 {
            frames -= 1;
            self.skip_frame = false;
        }
        Some(frames)
    }

    pub(crate) fn planes(&self) -> AudioPlanes<'_> {
        AudioPlanes::Float(&self.planes)
    }

    // ----- Réservoir de bits -----

    /// Ajoute `count` bits de `source` (à partir du bit `position`) au réservoir.
    fn put_bits(&mut self, source: &[u8], mut position: usize, mut count: usize) {
        while count > 0 {
            let take = count.min(24) as u32;
            let value = bits_at(source, position, take);
            position += take as usize;
            count -= take as usize;
            let mut remaining = take;
            while remaining > 0 {
                let byte = self.put_position / 8;
                let free = 8 - (self.put_position % 8) as u32;
                let step = free.min(remaining);
                let bits = (value >> (remaining - step)) & ((1 << step) - 1);
                if let Some(slot) = self.frame_data.get_mut(byte) {
                    *slot |= (bits << (free - step)) as u8;
                }
                self.put_position += step as usize;
                remaining -= step;
            }
        }
    }

    /// Met `len` bits du paquet (position `*packet_position`) en réserve ; `append` complète
    /// la trame commencée, sinon le réservoir repart de zéro (`save_bits` de la référence).
    fn save_bits(&mut self, packet: &[u8], packet_position: &mut usize, len: usize, append: bool) {
        let buflen = if append {
            (self.put_position + len).div_ceil(8)
        } else {
            (*packet_position % 8 + len).div_ceil(8)
        };
        if len == 0 || buflen > MAX_FRAMESIZE {
            self.packet_loss = true;
            return;
        }
        if !append {
            // Copie alignée sur l'octet : les bits de tête de l'octet de départ sont gardés
            // et sautés par le lecteur, comme la référence.
            self.frame_offset = *packet_position % 8;
            self.num_saved_bits = self.frame_offset + len;
            let start = *packet_position / 8;
            let bytes = self.num_saved_bits.div_ceil(8);
            let available = packet.len().saturating_sub(start).min(bytes);
            self.frame_data[..available].copy_from_slice(&packet[start..start + available]);
            self.frame_data[available..bytes + PADDING].fill(0);
            let tail = self.num_saved_bits % 8;
            if tail != 0 {
                self.frame_data[bytes - 1] &= 0xFF << (8 - tail);
            }
            self.put_position = self.num_saved_bits;
        } else {
            let first = self.put_position.div_ceil(8);
            let last = (self.put_position + len).div_ceil(8) + PADDING;
            self.frame_data[first.min(last)..last].fill(0);
            self.num_saved_bits += len;
            self.put_bits(packet, *packet_position, len);
        }
        *packet_position += len;
        self.frame_position = self.frame_offset;
    }

    // ----- Trame -----

    /// Longueur de la sous-trame commençant à `offset`.
    fn subframe_length(&self, bits: &mut FrameBits<'_>, offset: usize) -> io::Result<usize> {
        if offset == self.samples_per_frame - self.min_samples_per_subframe {
            return Ok(self.min_samples_per_subframe);
        }
        if bits.position() >= self.num_saved_bits {
            return Err(invalid_data("Trame WMA Pro tronquée"));
        }
        let shift = if self.max_subframe_len_bit {
            if bits.bit()? { 1 + bits.read(self.subframe_len_bits - 1)? } else { 0 }
        } else {
            bits.read(self.subframe_len_bits)?
        };
        let len = self.samples_per_frame.checked_shr(shift).unwrap_or(0);
        if len < self.min_samples_per_subframe || len > self.samples_per_frame {
            return Err(invalid_data("Longueur de sous-trame WMA Pro invalide"));
        }
        Ok(len)
    }

    /// Découpage de la trame en sous-trames pour chaque canal.
    fn decode_tile_header(&mut self, bits: &mut FrameBits<'_>) -> io::Result<()> {
        let channels = self.nb_channels;
        let mut num_samples = [0usize; MAX_CHANNELS];
        let mut contains = [false; MAX_CHANNELS];
        let mut channels_for_cur = channels;
        let mut min_channel_len = 0;
        for channel in &mut self.channels {
            channel.num_subframes = 0;
        }
        let fixed = self.max_num_subframes == 1 || bits.bit()?;
        loop {
            for c in 0..channels {
                contains[c] = if num_samples[c] == min_channel_len {
                    if fixed
                        || channels_for_cur == 1
                        || min_channel_len == self.samples_per_frame - self.min_samples_per_subframe
                    {
                        true
                    } else {
                        bits.bit()?
                    }
                } else {
                    false
                };
            }
            let subframe_len = self.subframe_length(bits, min_channel_len)?;
            min_channel_len += subframe_len;
            for c in 0..channels {
                let channel = &mut self.channels[c];
                if contains[c] {
                    if channel.num_subframes >= MAX_SUBFRAMES {
                        return Err(invalid_data("Trop de sous-trames WMA Pro"));
                    }
                    channel.subframe_len[channel.num_subframes] = subframe_len;
                    num_samples[c] += subframe_len;
                    channel.num_subframes += 1;
                    if num_samples[c] > self.samples_per_frame {
                        return Err(invalid_data("Sous-trames WMA Pro trop longues"));
                    }
                } else if num_samples[c] <= min_channel_len {
                    if num_samples[c] < min_channel_len {
                        channels_for_cur = 0;
                        min_channel_len = num_samples[c];
                    }
                    channels_for_cur += 1;
                }
            }
            if min_channel_len >= self.samples_per_frame {
                return Ok(());
            }
        }
    }

    fn decode_decorrelation_matrix(&mut self, bits: &mut FrameBits<'_>, group: usize) -> io::Result<()> {
        let sin64 = &codes().sin64;
        let n = self.chgroups[group].num_channels;
        let matrix = &mut self.chgroups[group].matrix;
        matrix.fill(0.0);
        let mut rotation = [0usize; MAX_CHANNELS * MAX_CHANNELS];
        for value in rotation.iter_mut().take(n * (n - 1) / 2) {
            *value = bits.read(6)? as usize;
        }
        for i in 0..n {
            matrix[n * i + i] = if bits.bit()? { 1.0 } else { -1.0 };
        }
        let mut offset = 0;
        for i in 1..n {
            for x in 0..i {
                for y in 0..=i {
                    let v1 = matrix[x * n + y];
                    let v2 = matrix[i * n + y];
                    let r = rotation[offset + x];
                    let (sinv, cosv) = if r < 32 {
                        (sin64[r], sin64[32 - r])
                    } else {
                        (sin64[64 - r], -sin64[r - 32])
                    };
                    matrix[y + x * n] = v1 * sinv - v2 * cosv;
                    matrix[y + i * n] = v1 * cosv + v2 * sinv;
                }
            }
            offset += i;
        }
        Ok(())
    }

    /// Groupes de canaux et transformations inter-canaux de la sous-trame.
    fn decode_channel_transform(&mut self, bits: &mut FrameBits<'_>) -> io::Result<()> {
        self.num_chgroups = 0;
        if self.nb_channels <= 1 {
            return Ok(());
        }
        if bits.bit()? {
            return Err(unsupported("Transformation de canaux WMA Pro non prise en charge"));
        }
        let mut remaining = self.channels_for_cur_subframe;
        while remaining > 0 && self.num_chgroups < self.channels_for_cur_subframe {
            let index = self.num_chgroups;
            let mut group = Group {
                matrix: self.chgroups[index].matrix,
                transform_band: self.chgroups[index].transform_band,
                ..Group::default()
            };
            if remaining > 2 {
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    if !self.channels[c].grouped && bits.bit()? {
                        group.channels[group.num_channels] = c;
                        group.num_channels += 1;
                        self.channels[c].grouped = true;
                    }
                }
            } else {
                group.num_channels = remaining;
                let mut added = 0;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    if !self.channels[c].grouped && added < MAX_CHANNELS {
                        group.channels[added] = c;
                        added += 1;
                    }
                    self.channels[c].grouped = true;
                }
                group.num_channels = group.num_channels.min(added);
                if added < remaining {
                    return Err(invalid_data("Groupes de canaux WMA Pro incohérents"));
                }
            }
            let n = group.num_channels;
            if n == 2 {
                if bits.bit()? {
                    if bits.bit()? {
                        return Err(unsupported("Transformation stéréo WMA Pro inconnue"));
                    }
                } else {
                    group.transform = true;
                    let value = if self.nb_channels == 2 { 1.0 } else { 0.703_125 };
                    group.matrix[..4].copy_from_slice(&[value, -value, value, value]);
                }
            } else if n > 2 && bits.bit()? {
                group.transform = true;
                self.chgroups[index] = group;
                if bits.bit()? {
                    self.decode_decorrelation_matrix(bits, index)?;
                } else if n <= 6 {
                    let start = DEFAULT_MATRIX_OFFSETS[n];
                    self.chgroups[index].matrix[..n * n]
                        .copy_from_slice(&DEFAULT_MATRICES[start..start + n * n]);
                }
                group = self.chgroups[index];
            }
            if group.transform {
                if !bits.bit()? {
                    for band in 0..self.num_bands {
                        group.transform_band[band] = bits.bit()?;
                    }
                } else {
                    group.transform_band[..self.num_bands].fill(true);
                }
            }
            self.chgroups[index] = group;
            remaining -= n;
            self.num_chgroups += 1;
        }
        Ok(())
    }

    /// Facteurs d'échelle des canaux de la sous-trame.
    fn decode_scale_factors(&mut self, bits: &mut FrameBits<'_>) -> io::Result<()> {
        let codes = codes();
        let num_bands = self.num_bands;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let table_idx = self.table_idx;
            let channel = &mut self.channels[c];
            let current = 1 - channel.scale_factor_idx;
            channel.scale_factors = current;
            if channel.reuse_sf {
                let map = &self.sf_offsets[table_idx][channel.table_idx];
                for band in 0..num_bands {
                    let source = map[band].min(MAX_BANDS - 1);
                    channel.saved_scale_factors[current][band] =
                        channel.saved_scale_factors[channel.scale_factor_idx][source];
                }
            }
            if channel.cur_subframe == 0 || bits.bit()? {
                if !channel.reuse_sf {
                    channel.scale_factor_step = bits.read(2)? as i32 + 1;
                    let mut value = 45 / channel.scale_factor_step;
                    for band in 0..num_bands {
                        value += codes.scale.decode(&mut bits.reader)? as i32 - 60;
                        channel.saved_scale_factors[current][band] = value;
                    }
                } else {
                    let mut band = 0;
                    while band < num_bands {
                        let index = codes.scale_rl.decode(&mut bits.reader)? as usize;
                        let (skip, value, positive) = match index {
                            0 => {
                                let code = bits.read(14)?;
                                ((code & 0x3F) >> 1, (code >> 6) as i32, code & 1 != 0)
                            }
                            1 => break,
                            _ => (
                                u32::from(SCALE_RL_RUN[index]),
                                i32::from(SCALE_RL_LEVEL[index]),
                                bits.bit()?,
                            ),
                        };
                        band += skip as usize;
                        if band >= num_bands {
                            return Err(invalid_data("Facteurs d'échelle WMA Pro invalides"));
                        }
                        let factor = &mut channel.saved_scale_factors[current][band];
                        *factor += if positive { value } else { -value };
                        band += 1;
                    }
                }
                channel.scale_factor_idx = current;
                channel.table_idx = table_idx;
                channel.reuse_sf = true;
            }
            let factors = &channel.saved_scale_factors[channel.scale_factors][..num_bands];
            channel.max_scale_factor = factors.iter().copied().max().unwrap_or(0);
        }
        Ok(())
    }

    /// Coefficients d'un canal : vecteurs de 4, 2 ou 1 valeurs, puis course/niveau.
    fn decode_coeffs(&mut self, bits: &mut FrameBits<'_>, c: usize) -> io::Result<()> {
        let codes = codes();
        let table = usize::from(bits.bit()?);
        let (run, level) = if table == 1 {
            (&COEF1_RUN[..], &COEF1_LEVEL[..])
        } else {
            (&COEF0_RUN[..], &COEF0_LEVEL[..])
        };
        let subframe_len = self.subframe_len;
        let transmit_num_vec = self.transmit_num_vec_coeffs;
        let channel = &mut self.channels[c];
        let base = channel.coeffs;
        let num_vec = channel.num_vec_coeffs;
        let coeffs = &mut channel.out[base..base + subframe_len];
        let mut rl_mode = false;
        let mut cur = 0usize;
        let mut zeros = 0usize;
        while (transmit_num_vec || !rl_mode) && cur + 3 < num_vec {
            let mut values = [0u32; 4];
            let index = codes.vec4.decode(&mut bits.reader)?;
            if index == 0 {
                for pair in 0..2 {
                    let index = codes.vec2.decode(&mut bits.reader)?;
                    if index == 0 {
                        for slot in 0..2 {
                            let mut value = codes.vec1.decode(&mut bits.reader)?;
                            if value == VEC1_ESCAPE {
                                value = value.wrapping_add(bits.large()?);
                            }
                            values[2 * pair + slot] = value;
                        }
                    } else {
                        let index = index - 1;
                        values[2 * pair] = index >> 4;
                        values[2 * pair + 1] = index & 0xF;
                    }
                }
            } else {
                let index = index - 1;
                values = [index >> 12, (index >> 8) & 0xF, (index >> 4) & 0xF, index & 0xF];
            }
            for value in values {
                if value != 0 {
                    let magnitude = value as f32;
                    coeffs[cur] = if bits.bit()? { magnitude } else { -magnitude };
                    zeros = 0;
                } else {
                    coeffs[cur] = 0.0;
                    zeros += 1;
                    rl_mode |= zeros > subframe_len >> 8;
                }
                cur += 1;
            }
        }
        if cur < subframe_len {
            coeffs[cur..].fill(0.0);
            // Course/niveau, échappements longs (version « Pro » de la référence).
            let vlc = &codes.coef[table];
            let mask = subframe_len - 1;
            let mut offset = cur;
            while offset < subframe_len {
                let code = vlc.decode(&mut bits.reader)? as usize;
                if code > 1 {
                    offset += usize::from(run.get(code).copied().unwrap_or(0));
                    let magnitude = level.get(code).copied().unwrap_or(0.0);
                    coeffs[offset & mask] = if bits.bit()? { magnitude } else { -magnitude };
                } else if code == 1 {
                    break;
                } else {
                    let magnitude = bits.large()? as f32;
                    if bits.bit()? {
                        if bits.bit()? {
                            if bits.bit()? {
                                return Err(invalid_data("Échappement WMA Pro invalide"));
                            }
                            offset += bits.read(self.esc_len)? as usize + 4;
                        } else {
                            offset += bits.read(2)? as usize + 1;
                        }
                    }
                    coeffs[offset & mask] = if bits.bit()? { magnitude } else { -magnitude };
                }
                offset += 1;
            }
            if offset > subframe_len {
                return Err(invalid_data("Débordement des coefficients WMA Pro"));
            }
        }
        Ok(())
    }

    /// Décorrélation inter-canaux, bande par bande : les bandes des canaux du groupe sont
    /// copiées puis recombinées, avec le même ordre d'accumulation que la référence.
    fn inverse_channel_transform(&mut self) {
        let table = self.table_idx;
        let subframe_len = self.subframe_len;
        for g in 0..self.num_chgroups {
            if !self.chgroups[g].transform {
                continue;
            }
            let n = self.chgroups[g].num_channels;
            let members = self.chgroups[g].channels;
            for band in 0..self.num_bands {
                let start = self.sfb_offsets[table][band];
                let end = self.sfb_offsets[table][band + 1].min(subframe_len).max(start);
                let len = end - start;
                if self.chgroups[g].transform_band[band] {
                    for (k, &c) in members[..n].iter().enumerate() {
                        let channel = &self.channels[c];
                        let base = channel.coeffs + start;
                        self.scratch[k * subframe_len..k * subframe_len + len]
                            .copy_from_slice(&channel.out[base..base + len]);
                    }
                    for (row, &c) in members[..n].iter().enumerate() {
                        let channel = &mut self.channels[c];
                        let base = channel.coeffs + start;
                        let target = &mut channel.out[base..base + len];
                        target.fill(0.0);
                        for k in 0..n {
                            let weight = self.chgroups[g].matrix[row * n + k];
                            let source = &self.scratch[k * subframe_len..k * subframe_len + len];
                            for (value, &data) in target.iter_mut().zip(source) {
                                *value += data * weight;
                            }
                        }
                    }
                } else if self.nb_channels == 2 {
                    let factor = (181.0f64 / 128.0) as f32;
                    for &c in &members[..2] {
                        let channel = &mut self.channels[c];
                        let base = channel.coeffs + start;
                        for value in &mut channel.out[base..base + len] {
                            *value *= factor;
                        }
                    }
                }
            }
        }
    }

    /// Fenêtre sinus et recouvrement avec la sous-trame précédente.
    fn window(&mut self) {
        let subframe_len = self.subframe_len;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let channel = &mut self.channels[c];
            let mut winlen = channel.prev_block_len;
            let mut start = channel.coeffs - winlen / 2;
            if subframe_len < winlen {
                start += (winlen - subframe_len) / 2;
                winlen = subframe_len;
            }
            let window = &self.windows[(log2(winlen as u32) - BLOCK_MIN_BITS) as usize];
            let region = &mut channel.out[start..start + winlen];
            for t in 0..winlen / 2 {
                let (s0, s1) = (region[t], region[winlen - 1 - t]);
                let (wi, wj) = (window[t], window[winlen - 1 - t]);
                region[t] = s0 * wj - s1 * wi;
                region[winlen - 1 - t] = s0 * wi + s1 * wj;
            }
            channel.prev_block_len = subframe_len;
        }
    }

    /// Décode une sous-trame (un bloc commun à un ou plusieurs canaux).
    fn decode_subframe(&mut self, bits: &mut FrameBits<'_>) -> io::Result<()> {
        let spf = self.samples_per_frame;
        let mut offset = spf;
        let mut subframe_len = spf;
        for channel in &mut self.channels {
            channel.grouped = false;
            if offset > channel.decoded_samples {
                offset = channel.decoded_samples;
                subframe_len = channel.subframe_len[channel.cur_subframe.min(MAX_SUBFRAMES)];
            }
        }
        let mut total = (spf * self.nb_channels) as i64;
        self.channels_for_cur_subframe = 0;
        for c in 0..self.nb_channels {
            let channel = &mut self.channels[c];
            total -= channel.decoded_samples as i64;
            let length = channel.subframe_len[channel.cur_subframe.min(MAX_SUBFRAMES)];
            if offset == channel.decoded_samples && subframe_len == length {
                total -= length as i64;
                channel.decoded_samples += length;
                self.channel_indexes[self.channels_for_cur_subframe] = c;
                self.channels_for_cur_subframe += 1;
            }
        }
        if total == 0 {
            self.parsed_all_subframes = true;
        }
        if subframe_len == 0 || !subframe_len.is_power_of_two() {
            return Err(invalid_data("Sous-trame WMA Pro invalide"));
        }
        self.table_idx = log2((spf / subframe_len) as u32) as usize;
        self.num_bands = self.num_sfb[self.table_idx];
        let coeffs = offset + spf / 2;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            self.channels[c].coeffs = coeffs;
        }
        self.subframe_len = subframe_len;
        self.esc_len = log2(subframe_len as u32 - 1) + 1;

        // En-tête étendu : bits de remplissage.
        if bits.bit()? {
            let mut fill = bits.read(2)? as usize;
            if fill == 0 {
                let width = bits.read(4)?;
                fill = bits.read(width)? as usize + 1;
            }
            if bits.position() + fill > self.num_saved_bits {
                return Err(invalid_data("Remplissage WMA Pro invalide"));
            }
            bits.skip(fill)?;
        }
        if bits.bit()? {
            return Err(unsupported("Bit réservé WMA Pro"));
        }
        self.decode_channel_transform(bits)?;

        let mut transmit = false;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let coded = bits.bit()?;
            self.channels[c].transmit_coefs = coded;
            transmit |= coded;
        }
        if transmit {
            let mut quant_step = (90 * self.bits_per_sample as i32) >> 4;
            self.transmit_num_vec_coeffs = bits.bit()?;
            if self.transmit_num_vec_coeffs {
                let width = log2(((subframe_len + 3) / 4) as u32) + 1;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    let count = (bits.read(width)? as usize) << 2;
                    if count > subframe_len {
                        return Err(invalid_data("Coefficients vectoriels WMA Pro trop nombreux"));
                    }
                    self.channels[c].num_vec_coeffs = count;
                }
            } else {
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    self.channels[c].num_vec_coeffs = subframe_len;
                }
            }
            let mut step = bits.reader.read_signed(6)?;
            quant_step += step;
            if step == -32 || step == 31 {
                let negative = step == -32;
                let mut quant = 0;
                while bits.position() + 5 < self.num_saved_bits {
                    step = bits.read(5)? as i32;
                    if step != 31 {
                        break;
                    }
                    quant += 31;
                }
                quant_step += if negative { -(quant + step) } else { quant + step };
            }
            if self.channels_for_cur_subframe == 1 {
                self.channels[self.channel_indexes[0]].quant_step = quant_step;
            } else {
                let modifier_len = bits.read(3)?;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    self.channels[c].quant_step = quant_step;
                    if bits.bit()? {
                        self.channels[c].quant_step += if modifier_len > 0 {
                            bits.read(modifier_len)? as i32 + 1
                        } else {
                            1
                        };
                    }
                }
            }
            self.decode_scale_factors(bits)?;
        }

        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            if self.channels[c].transmit_coefs && bits.position() < self.num_saved_bits {
                // Comme la référence, une erreur ici laisse les coefficients déjà lus.
                let _ = self.decode_coeffs(bits, c);
            } else {
                let channel = &mut self.channels[c];
                let base = channel.coeffs;
                channel.out[base..base + subframe_len].fill(0.0);
            }
        }

        if transmit {
            self.inverse_channel_transform();
            let size = (log2(subframe_len as u32) - BLOCK_MIN_BITS) as usize;
            let table = self.table_idx;
            for i in 0..self.channels_for_cur_subframe {
                let c = self.channel_indexes[i];
                let channel = &mut self.channels[c];
                let base = channel.coeffs;
                for band in 0..self.num_bands {
                    let start = self.sfb_offsets[table][band];
                    let end = self.sfb_offsets[table][band + 1].min(subframe_len);
                    let factor = channel.saved_scale_factors[channel.scale_factors][band];
                    let exponent = channel.quant_step
                        - (channel.max_scale_factor - factor) * channel.scale_factor_step;
                    let quant = quant_scale(exponent);
                    let end = end.max(start);
                    let source = &channel.out[base + start..base + end];
                    for (target, &value) in self.tmp[start..end].iter_mut().zip(source) {
                        *target = value * quant;
                    }
                }
                let Some(imdct) = &self.imdct[size] else {
                    return Err(invalid_data("Taille de sous-trame WMA Pro inattendue"));
                };
                imdct.dct4(&self.tmp[..subframe_len], &mut self.dct_output[..subframe_len], &mut self.dct);
                // Demi-IMDCT : DCT-IV renversée.
                for (m, value) in channel.out[base..base + subframe_len].iter_mut().enumerate() {
                    *value = self.dct_output[subframe_len - 1 - m];
                }
            }
        }

        self.window();
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let channel = &mut self.channels[c];
            if channel.cur_subframe >= channel.num_subframes {
                return Err(invalid_data("Sous-trame WMA Pro en trop"));
            }
            channel.cur_subframe += 1;
        }
        Ok(())
    }

    /// Décode une trame depuis le réservoir ; rend « d'autres trames suivent ». Une erreur
    /// marque le paquet perdu (`packet_loss`) et rend `false`.
    fn decode_frame(&mut self, output: &mut Option<usize>) -> bool {
        let data = std::mem::take(&mut self.frame_data);
        let result = self.decode_frame_bits(&data, output);
        self.frame_data = data;
        match result {
            Ok(more) => more,
            Err(_) => {
                self.packet_loss = true;
                false
            }
        }
    }

    fn decode_frame_bits(&mut self, data: &[u8], output: &mut Option<usize>) -> io::Result<bool> {
        let mut bits = FrameBits::at(data, self.frame_position)?;
        let result = self.decode_frame_inner(&mut bits, output);
        self.frame_position = bits.position();
        result
    }

    fn decode_frame_inner(&mut self, bits: &mut FrameBits<'_>, output: &mut Option<usize>) -> io::Result<bool> {
        let spf = self.samples_per_frame;
        let len = if self.len_prefix { bits.read(self.log2_frame_size)? as usize } else { 0 };
        self.decode_tile_header(bits)?;
        if self.nb_channels > 1 && bits.bit()? && bits.bit()? {
            // Post-traitement inter-canaux : ignoré, comme la référence.
            bits.skip(4 * self.nb_channels * self.nb_channels)?;
        }
        if self.dynamic_range_compression {
            bits.read(8)?;
        }
        let trim_bits = log2((spf * 2) as u32);
        if bits.bit()? {
            if bits.bit()? {
                self.trim_start = bits.read(trim_bits)? as usize;
            }
            if bits.bit()? {
                self.trim_end = bits.read(trim_bits)? as usize;
            }
        } else {
            self.trim_start = 0;
            self.trim_end = 0;
        }
        self.parsed_all_subframes = false;
        for channel in &mut self.channels {
            channel.decoded_samples = 0;
            channel.cur_subframe = 0;
            channel.reuse_sf = false;
        }
        while !self.parsed_all_subframes {
            self.decode_subframe(bits)?;
        }

        // Trame rendue (sauf la première après un `reset`), puis demi-sous-trame conservée.
        let start = self.output_len;
        if !self.skip_frame {
            for (channel, plane) in self.channels.iter().zip(&mut self.planes) {
                if plane.len() < start + spf {
                    plane.resize(start + spf, 0.0);
                }
                plane[start..start + spf].copy_from_slice(&channel.out[..spf]);
            }
            *output = Some(start);
        }
        for channel in &mut self.channels {
            channel.out.copy_within(spf..spf + spf / 2, 0);
        }
        self.skip_frame = false;

        if self.len_prefix {
            let consumed = bits.position() - self.frame_offset;
            if len != consumed + 2 {
                return Err(invalid_data("Longueur de trame WMA Pro incohérente"));
            }
            bits.skip(len - consumed - 1)?;
        } else {
            while bits.position() < self.num_saved_bits && !bits.bit()? {}
        }
        bits.bit()
    }

    // ----- Paquet -----

    /// Fin d'un appel de la référence : réserve du reste, découpes, puis `false` si le
    /// paquet est abandonné.
    fn finish_call(&mut self, packet: &[u8], position: &mut usize, output: Option<usize>) -> bool {
        let total = packet.len() * 8;
        if *position > total {
            self.packet_loss = true;
        }
        if self.packet_done && !self.packet_loss && *position < total {
            let remaining = total - *position;
            self.save_bits(packet, position, remaining, false);
        }
        if self.packet_loss {
            return false;
        }
        let spf = self.samples_per_frame;
        if let Some(start) = output {
            let mut length = spf;
            let mut keep = true;
            if self.trim_start > 0 {
                if self.trim_start < length {
                    let trim = self.trim_start;
                    for plane in &mut self.planes {
                        plane.copy_within(start + trim..start + length, start);
                    }
                    length -= trim;
                } else {
                    keep = false;
                }
            }
            if self.trim_end > 0 {
                if self.trim_end < length {
                    length -= self.trim_end;
                } else {
                    keep = false;
                }
            }
            if keep {
                self.output_len = start + length;
            }
        }
        self.trim_start = 0;
        self.trim_end = 0;
        true
    }

    /// Décode un paquet entier (les appels successifs de la référence sur un même paquet).
    fn decode_packet(&mut self, packet: &[u8]) -> io::Result<()> {
        let total = packet.len() * 8;
        let mut position = 0usize;
        // Premier appel : en-tête du paquet et fin de la trame précédente.
        self.packet_done = false;
        let sequence = bits_at(packet, 0, 4);
        let prev_bits = bits_at(packet, 6, self.log2_frame_size) as usize;
        position += 6 + self.log2_frame_size as usize;
        if !self.packet_loss && (self.packet_sequence_number + 1) & 0xF != sequence {
            self.packet_loss = true;
        }
        self.packet_sequence_number = sequence;
        let mut output = None;
        if prev_bits > 0 {
            let mut length = prev_bits;
            let remaining = total - position;
            if length >= remaining {
                length = remaining;
                self.packet_done = true;
            }
            self.save_bits(packet, &mut position, length, true);
            if !self.packet_loss {
                self.decode_frame(&mut output);
            }
        }
        if self.packet_loss {
            self.num_saved_bits = 0;
            self.packet_loss = false;
        }
        if !self.finish_call(packet, &mut position, output) {
            return Err(invalid_data("Paquet WMA Pro perdu"));
        }
        // Appels suivants : une trame par appel tant que le paquet n'est pas consommé.
        let mut guard = 0;
        while position / 8 < packet.len() && guard <= total {
            guard += 1;
            let before = (position, self.frame_position, self.num_saved_bits);
            let remaining = total - position;
            let mut output = None;
            let frame_size = if self.len_prefix && remaining > self.log2_frame_size as usize {
                bits_at(packet, position, self.log2_frame_size) as usize
            } else {
                0
            };
            if self.len_prefix && frame_size > 0 && frame_size <= remaining {
                self.save_bits(packet, &mut position, frame_size, false);
                if !self.packet_loss {
                        self.packet_done = !self.decode_frame(&mut output);
                }
            } else if !self.len_prefix && self.num_saved_bits > self.frame_position {
                self.packet_done = !self.decode_frame(&mut output);
            } else {
                self.packet_done = true;
            }
            if !self.finish_call(packet, &mut position, output) {
                return Ok(());
            }
            if output.is_none() && before == (position, self.frame_position, self.num_saved_bits) && !self.packet_done {
                break;
            }
            if self.packet_done && position / 8 >= packet.len() {
                break;
            }
        }
        Ok(())
    }
}

impl PacketDecoder for WmaProDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Un paquet vide (fin de flux) ne rend rien : la référence ne vide pas le décodeur.
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        self.output_len = 0;
        if !packet.is_empty() {
            if packet.len() < self.block_align {
                self.packet_loss = true;
                return Err(invalid_data("Paquet WMA Pro trop court"));
            }
            let packet = &packet[..self.block_align];
            let result = self.decode_packet(packet);
            if result.is_err() && self.output_len == 0 {
                result?;
            }
        }
        Ok(AudioBlock {
            spec: self.spec,
            frames: self.output_len,
            planes: AudioPlanes::Float(&self.planes),
        })
    }

    /// Comme le `flush` de la référence : sortie en attente effacée, paquet suivant traité
    /// comme après une perte, première trame non rendue.
    fn reset(&mut self) {
        let spf = self.samples_per_frame;
        for channel in &mut self.channels {
            channel.out[..spf].fill(0.0);
        }
        self.packet_loss = true;
        self.skip_frame = true;
    }
}

#[cfg(test)]
#[path = "wma_pro_decoder_tests.rs"]
mod tests;
