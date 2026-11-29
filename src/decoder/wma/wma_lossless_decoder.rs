//! Décodeur WMA Lossless (format 0x0163).
//!
//! Un paquet (`block_align` octets) porte un en-tête (numéro de séquence, bits terminant la
//! trame du paquet précédent) puis des trames de `samples_per_frame` échantillons, chacune
//! découpée en tuiles (sous-trames). Une tuile « repère » réinitialise les filtres et transmet
//! leurs paramètres. Chaque canal : résidus en codes de Rice adaptatifs (moyenne glissante),
//! puis filtres inverses en cascade : LMS en cascade par canal (CDLMS), LMS multicanal (MCLMS),
//! décorrélation stéréo, filtre AC, puis quantification.
//!
//! Aucune spécification publique : le comportement de référence est celui du décodeur de
//! FFmpeg, jusqu'à son automate de paquets (sans préfixe de longueur, une trame n'est décodée
//! qu'une fois complétée par le paquet suivant) et à ses arithmétiques entières modulo 2^32.

use crate::decoder::{
    AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data, unsupported,
};
use crate::source::format::asf::AsfAudioStream;
use std::io;

const MAX_CHANNELS: usize = 8;
const MAX_SUBFRAMES: usize = 32;
const MAX_FRAME_SIZE: usize = 32768;
const MAX_ORDER: usize = 256;
const BLOCK_MAX_SIZE: usize = 1 << 14;
const MAX_LMS: usize = 9;
/// Octets de garde du tampon de trame : un débordement lit des zéros.
const PADDING: usize = 64;

/// Filtre LMS d'une cascade CDLMS.
struct Lms {
    order: usize,
    scaling: u32,
    coefs: [i16; MAX_ORDER + 8],
    /// Historique : 32 bits pour les flux 24 bits, 16 bits sinon (produits plus rapides).
    prev: [i32; MAX_ORDER * 2 + 16],
    prev16: [i16; MAX_ORDER * 2 + 16],
    updates: [i16; MAX_ORDER * 2 + 16],
    recent: usize,
}

impl Lms {
    fn new() -> Self {
        Self {
            order: 0,
            scaling: 0,
            coefs: [0; MAX_ORDER + 8],
            prev: [0; MAX_ORDER * 2 + 16],
            prev16: [0; MAX_ORDER * 2 + 16],
            updates: [0; MAX_ORDER * 2 + 16],
            recent: 0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Channel {
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    transient_counter: usize,
    /// Prochaine position d'écriture dans la sortie.
    write: usize,
}

/// Lecture MSB au comportement du lecteur « vérifié » de FFmpeg : la position ne dépasse
/// jamais la taille annoncée + 8 bits, et les octets suivants du tampon restent lisibles
/// (zéros au-delà de la tranche). Le décodage de trames tronquées en dépend.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    size: usize,
}

impl Bits<'_> {
    /// 64 bits à partir de la position, alignés à gauche (57 bits valides au moins).
    #[inline(always)]
    fn window(&self) -> u64 {
        let at = self.pos >> 3;
        let word = match self.data.get(at..at + 8) {
            Some(bytes) => u64::from_be_bytes(bytes.try_into().unwrap()),
            None => (0..8).fold(0u64, |word, index| {
                (word << 8) | u64::from(self.data.get(at + index).copied().unwrap_or(0))
            }),
        };
        word << (self.pos & 7)
    }

    #[inline(always)]
    fn advance(&mut self, count: usize) {
        self.pos = (self.pos + count).min(self.size + 8);
    }

    /// `get_bits` (25 bits au plus) ou `get_bits_long` (32 au plus).
    #[inline(always)]
    fn read(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        if count > 25 {
            let high = self.read(16);
            return (high << (count - 16)) | self.read(count - 16);
        }
        let value = (self.window() >> (64 - count)) as u32;
        self.advance(count as usize);
        value
    }

    #[inline(always)]
    fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    /// Entier signé sur `count` bits (32 au plus).
    fn signed(&mut self, count: u32) -> i32 {
        if count == 0 {
            return 0;
        }
        let value = self.read(count);
        ((value << (32 - count)) as i32) >> (32 - count)
    }

    fn peek(&self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        (self.window() >> (64 - count)) as u32
    }

    fn skip(&mut self, count: usize) {
        self.advance(count);
    }

    fn remaining(&self) -> isize {
        self.size as isize - self.pos as isize
    }
}

/// log2 entier (0 pour 0), comme `av_log2`.
fn log2(value: u32) -> u32 {
    31u32.saturating_sub(value.max(1).leading_zeros())
}

/// log2 arrondi au-dessus, comme `av_ceil_log2`.
fn ceil_log2(value: u32) -> u32 {
    log2(value.wrapping_sub(1).wrapping_shl(1))
}

fn sign(value: i32) -> i32 {
    (value > 0) as i32 - (value < 0) as i32
}

/// Résultat de `decode_frame` : trames suivantes annoncées, fin de paquet, ou erreur.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameEnd {
    More,
    Last,
    Error,
}

pub(crate) struct WmaLosslessDecoder {
    spec: AudioSpec,
    channels: usize,
    bits_per_sample: u32,
    block_align: usize,
    len_prefix: bool,
    dynamic_range_compression: bool,
    v3_rtm: bool,
    samples_per_frame: usize,
    log2_frame_size: u32,
    max_num_subframes: usize,
    min_samples_per_subframe: usize,
    max_frame_size: usize,

    // Réservoir de bits : trame(s) en cours, lue(s) par `gb_pos` jusqu'à `num_saved_bits`.
    frame_data: Vec<u8>,
    put_bits: usize,
    num_saved_bits: usize,
    frame_offset: usize,
    gb_pos: usize,
    gb_size: usize,
    packet_offset: usize,
    packet_sequence_number: u32,
    packet_loss: bool,
    packet_done: bool,

    // Trame et tuiles.
    channel: [Channel; MAX_CHANNELS],
    parsed_all_subframes: bool,
    seekable_tile: bool,
    do_ac_filter: bool,
    do_inter_ch_decorr: bool,
    do_mclms: bool,
    acfilter_order: usize,
    acfilter_scaling: u32,
    acfilter_coeffs: [i16; 16],
    acfilter_prev: [[i32; 16]; MAX_CHANNELS],
    mclms_order: usize,
    mclms_scaling: u32,
    mclms_coeffs: Vec<i16>,
    mclms_coeffs_cur: [i16; MAX_CHANNELS * MAX_CHANNELS],
    mclms_prev: Vec<i32>,
    mclms_updates: Vec<i32>,
    mclms_recent: usize,
    movave_scaling: u32,
    quant_stepsize: u32,
    cdlms: Vec<Lms>,
    cdlms_ttl: [usize; MAX_CHANNELS],
    is_channel_coded: [bool; MAX_CHANNELS],
    update_speed: [i16; MAX_CHANNELS],
    ave_sum: [u32; MAX_CHANNELS],
    residues: Vec<Vec<i32>>,

    // Sortie : trames du dernier paquet, bout à bout.
    planes: Vec<Vec<i32>>,
    out_len: usize,
    /// Échantillons de la trame en cours.
    frame_samples: usize,
    /// Mode comptage : tuiles lues sans filtres ni écriture de la sortie.
    counting: bool,
}

impl WmaLosslessDecoder {
    pub(crate) fn new(stream: &AsfAudioStream) -> io::Result<Self> {
        let block_align = usize::from(stream.block_align);
        if block_align == 0 {
            return Err(invalid_data("Taille de paquet WMA Lossless nulle"));
        }
        let extra = &stream.extra;
        if extra.len() < 18 {
            return Err(unsupported("En-tête WMA Lossless trop court"));
        }
        let bits_per_sample = u32::from(u16::from_le_bytes([extra[0], extra[1]]));
        let channel_mask = u32::from_le_bytes([extra[2], extra[3], extra[4], extra[5]]);
        let decode_flags = u32::from(u16::from_le_bytes([extra[14], extra[15]]));
        if bits_per_sample != 16 && bits_per_sample != 24 {
            return Err(unsupported("Profondeur WMA Lossless non prise en charge"));
        }
        // Le masque de canaux, s'il existe, fixe leur nombre (comme FFmpeg).
        let channels = match channel_mask {
            0 => usize::from(stream.channels),
            mask => mask.count_ones() as usize,
        };
        let rate = stream.sample_rate;
        if channels == 0 || channels > MAX_CHANNELS || rate == 0 {
            return Err(unsupported("Paramètres WMA Lossless non pris en charge"));
        }
        let mut frame_len_bits: i32 = match rate {
            ..=16_000 => 9,
            ..=22_050 => 10,
            ..=48_000 => 11,
            ..=96_000 => 12,
            _ => 13,
        };
        frame_len_bits += match decode_flags & 6 {
            2 => 1,
            4 => -1,
            6 => -2,
            _ => 0,
        };
        let samples_per_frame = 1usize << frame_len_bits;
        let max_num_subframes = 1usize << ((decode_flags & 0x38) >> 3);
        if max_num_subframes > MAX_SUBFRAMES || samples_per_frame > BLOCK_MAX_SIZE {
            return Err(invalid_data("Découpage WMA Lossless invalide"));
        }
        let max_frame_size = MAX_FRAME_SIZE * channels;
        Ok(Self {
            spec: AudioSpec {
                sample_rate: rate,
                channels: channels as u16,
                format: SampleFormat::Int {
                    bits: bits_per_sample as u8,
                },
            },
            channels,
            bits_per_sample,
            block_align,
            len_prefix: decode_flags & 0x40 != 0,
            dynamic_range_compression: decode_flags & 0x80 != 0,
            v3_rtm: decode_flags & 0x100 != 0,
            samples_per_frame,
            log2_frame_size: log2(block_align as u32) + 4,
            max_num_subframes,
            min_samples_per_subframe: samples_per_frame / max_num_subframes,
            max_frame_size,
            frame_data: vec![0; max_frame_size + PADDING],
            put_bits: 0,
            num_saved_bits: 0,
            frame_offset: 0,
            gb_pos: 0,
            gb_size: 0,
            packet_offset: 0,
            packet_sequence_number: 0,
            packet_loss: true,
            packet_done: false,
            channel: [Channel::default(); MAX_CHANNELS],
            parsed_all_subframes: false,
            seekable_tile: false,
            do_ac_filter: false,
            do_inter_ch_decorr: false,
            do_mclms: false,
            acfilter_order: 0,
            acfilter_scaling: 0,
            acfilter_coeffs: [0; 16],
            acfilter_prev: [[0; 16]; MAX_CHANNELS],
            mclms_order: 0,
            mclms_scaling: 0,
            mclms_coeffs: vec![0; MAX_CHANNELS * MAX_CHANNELS * 32],
            mclms_coeffs_cur: [0; MAX_CHANNELS * MAX_CHANNELS],
            mclms_prev: vec![0; MAX_CHANNELS * 2 * 32],
            mclms_updates: vec![0; MAX_CHANNELS * 2 * 32],
            mclms_recent: 0,
            movave_scaling: 0,
            quant_stepsize: 0,
            cdlms: (0..channels * MAX_LMS).map(|_| Lms::new()).collect(),
            cdlms_ttl: [0; MAX_CHANNELS],
            is_channel_coded: [false; MAX_CHANNELS],
            update_speed: [0; MAX_CHANNELS],
            ave_sum: [0; MAX_CHANNELS],
            residues: vec![vec![0; BLOCK_MAX_SIZE]; channels],
            planes: vec![vec![0; 4 * samples_per_frame]; channels],
            out_len: 0,
            frame_samples: 0,
            counting: false,
        })
    }

    pub(crate) fn samples_per_frame(&self) -> usize {
        self.samples_per_frame
    }

    pub(crate) fn planes(&self) -> AudioPlanes<'_> {
        AudioPlanes::Int(&self.planes)
    }

    // ---- Réservoir de bits ----

    /// Écrit `count` bits (32 au plus) à la fin du réservoir, octet par octet.
    fn put(&mut self, count: u32, value: u32) {
        let mut remaining = count;
        while remaining > 0 {
            let used = (self.put_bits & 7) as u32;
            let take = (8 - used).min(remaining);
            let bits = (value >> (remaining - take)) & ((1 << take) - 1);
            let shift = 8 - used - take;
            let mask = (((1u32 << take) - 1) << shift) as u8;
            if let Some(slot) = self.frame_data.get_mut(self.put_bits >> 3) {
                *slot = (*slot & !mask) | ((bits << shift) as u8);
            }
            self.put_bits += take as usize;
            remaining -= take;
        }
    }

    /// Copie `count` bits commençant à l'octet `start` de `data`.
    fn copy_bits(&mut self, data: &[u8], start: usize, count: usize) {
        let bytes = count / 8;
        if self.put_bits % 8 == 0 {
            let at = self.put_bits / 8;
            let available = data.len().saturating_sub(start).min(bytes);
            let end = (at + bytes).min(self.frame_data.len());
            let length = (end - at).min(available);
            self.frame_data[at..at + length].copy_from_slice(&data[start..start + length]);
            self.frame_data[at + length..end].fill(0);
            self.put_bits += bytes * 8;
        } else {
            for index in 0..bytes {
                let byte = data.get(start + index).copied().unwrap_or(0);
                self.put(8, u32::from(byte));
            }
        }
        let rest = (count % 8) as u32;
        if rest > 0 {
            let byte = data.get(start + bytes).copied().unwrap_or(0);
            self.put(rest, u32::from(byte) >> (8 - rest));
        }
    }

    /// Met `len` bits du paquet en réserve, à la suite de la réserve (`append`) ou à sa place.
    fn save_bits(&mut self, bits: &mut Bits<'_>, len: isize, append: bool) {
        if !append {
            self.frame_offset = bits.pos & 7;
            self.num_saved_bits = self.frame_offset;
            self.put_bits = 0;
        }
        let buffer_len = (self.num_saved_bits as isize + len + 8) >> 3;
        if len <= 0 || buffer_len > self.max_frame_size as isize {
            self.packet_loss = true;
            self.num_saved_bits = 0;
            return;
        }
        let mut len = len as usize;
        self.num_saved_bits += len;
        if !append {
            let count = self.num_saved_bits;
            self.copy_bits(bits.data, bits.pos >> 3, count);
        } else {
            let align = (8 - (bits.pos & 7)).min(len);
            let value = bits.read(align as u32);
            self.put(align as u32, value);
            len -= align;
            self.copy_bits(bits.data, bits.pos >> 3, len);
        }
        bits.pos += len;
        // Octet partiel complété de zéros, comme un vidage du tampon d'écriture.
        if self.put_bits % 8 != 0 {
            let remaining = 8 - (self.put_bits & 7) as u32;
            let saved = self.put_bits;
            self.put(remaining, 0);
            self.put_bits = saved;
        }
        self.gb_size = self.num_saved_bits;
        self.gb_pos = self.frame_offset;
    }

    // ---- Paquets ----

    /// Un appel de l'automate de paquets de la référence sur `data` (reste du paquet) :
    /// rend les octets consommés, ou une erreur (le reste du paquet est alors abandonné).
    fn decode_packet(&mut self, data: &[u8]) -> Result<usize, ()> {
        self.frame_samples = 0;
        let mut bits;
        if self.packet_done || self.packet_loss {
            self.packet_done = false;
            let size = data.len().min(self.block_align);
            bits = Bits {
                data: &data[..size],
                pos: 0,
                size: size * 8,
            };
            let sequence = bits.read(4);
            bits.read(1); // Trame repère dans le paquet : inutilisé.
            bits.read(1); // Paquet raccordé : non géré par la référence non plus.
            let mut prev_frame_bits = bits.read(self.log2_frame_size) as isize;
            if !self.packet_loss && ((self.packet_sequence_number + 1) & 0xF) != sequence {
                // Perte de paquet : la trame à cheval est abandonnée.
                self.packet_loss = true;
            }
            self.packet_sequence_number = sequence;
            if prev_frame_bits > 0 {
                let remaining = bits.remaining();
                if prev_frame_bits >= remaining {
                    prev_frame_bits = remaining;
                    self.packet_done = true;
                }
                self.save_bits(&mut bits, prev_frame_bits, true);
                if prev_frame_bits < remaining && !self.packet_loss {
                    self.decode_frame();
                }
            }
            if self.packet_loss {
                self.num_saved_bits = 0;
                self.packet_loss = false;
                self.put_bits = 0;
            }
        } else {
            bits = Bits {
                data,
                pos: self.packet_offset,
                size: data.len() * 8,
            };
            let width = self.log2_frame_size;
            let frame_size = if self.len_prefix && bits.remaining() > width as isize {
                bits.peek(width) as isize
            } else {
                0
            };
            if frame_size > 0 && frame_size <= bits.remaining() {
                self.save_bits(&mut bits, frame_size, false);
                if !self.packet_loss {
                    self.packet_done = self.decode_frame() == FrameEnd::Last;
                }
            } else if !self.len_prefix && self.num_saved_bits > self.gb_pos {
                // Sans préfixe de longueur : trames de la réserve, complétée au paquet suivant.
                self.packet_done = self.decode_frame() == FrameEnd::Last;
            } else {
                self.packet_done = true;
            }
        }
        if bits.remaining() < 0 {
            self.packet_loss = true;
        }
        if self.packet_done && !self.packet_loss && bits.remaining() > 0 {
            let remaining = bits.remaining();
            self.save_bits(&mut bits, remaining, false);
        }
        self.packet_offset = bits.pos & 7;
        if self.packet_loss {
            Err(())
        } else {
            Ok(bits.pos >> 3)
        }
    }

    /// Ajoute la trame décodée (s'il y en a une) à la sortie.
    fn emit_frame(&mut self) {
        self.out_len += self.frame_samples;
        self.frame_samples = 0;
    }

    /// Place pour une trame de plus en sortie.
    fn reserve_frame(&mut self) {
        let needed = self.out_len + self.samples_per_frame;
        for plane in &mut self.planes {
            if plane.len() < needed {
                plane.resize(needed.max(plane.len() * 2), 0);
            }
        }
    }

    // ---- Trames ----

    /// Décode une trame depuis la réserve ; `frame_samples` reçoit sa longueur rendue.
    fn decode_frame(&mut self) -> FrameEnd {
        if !self.counting {
            self.reserve_frame();
        }
        let data = std::mem::take(&mut self.frame_data);
        let mut reader = Bits {
            data: &data,
            pos: self.gb_pos,
            size: self.gb_size,
        };
        let result = self.decode_frame_bits(&mut reader);
        self.gb_pos = reader.pos;
        self.frame_data = data;
        match result {
            Ok(end) => end,
            Err(_) => {
                // Lecture hors du tampon : traitée comme une trame abîmée.
                self.packet_loss = true;
                self.frame_samples = 0;
                FrameEnd::Last
            }
        }
    }

    fn decode_frame_bits(&mut self, reader: &mut Bits<'_>) -> io::Result<FrameEnd> {
        let mut samples = self.samples_per_frame;
        self.frame_samples = 0;
        let length = if self.len_prefix {
            reader.read(self.log2_frame_size) as usize
        } else {
            0
        };
        if !self.decode_tile_header(reader)? {
            self.packet_loss = true;
            return Ok(FrameEnd::Error);
        }
        if self.dynamic_range_compression {
            reader.read(8); // Gain DRC, ignoré.
        }
        if reader.bit() {
            let width = log2(self.samples_per_frame as u32 * 2);
            if reader.bit() {
                reader.read(width); // Retrait initial annoncé, ignoré par la référence.
            }
            if reader.bit() {
                let skip = reader.read(width) as usize;
                if skip >= samples {
                    return Ok(FrameEnd::Error);
                }
                samples -= skip;
            }
        }
        self.parsed_all_subframes = false;
        let start = self.out_len;
        for channel in &mut self.channel[..self.channels] {
            channel.decoded_samples = 0;
            channel.cur_subframe = 0;
            channel.write = start;
        }
        while !self.parsed_all_subframes {
            let decoded = self.channel[0].decoded_samples;
            if !self.decode_subframe(reader)? {
                self.packet_loss = true;
                self.frame_samples = decoded;
                return Ok(FrameEnd::Last);
            }
        }
        self.frame_samples = samples;
        if self.len_prefix {
            let read = reader.pos.wrapping_sub(self.frame_offset);
            if length != read + 2 {
                self.packet_loss = true;
                return Ok(FrameEnd::Last);
            }
            reader.skip(length - read - 1);
        }
        Ok(if reader.bit() { FrameEnd::More } else { FrameEnd::Last })
    }

    fn subframe_length(&self, reader: &mut Bits<'_>, offset: usize) -> io::Result<usize> {
        if offset == self.samples_per_frame - self.min_samples_per_subframe {
            return Ok(self.min_samples_per_subframe);
        }
        let width = log2(self.max_num_subframes as u32 - 1) + 1;
        let ratio = reader.read(width) as usize;
        let length = self.min_samples_per_subframe * (ratio + 1);
        if length < self.min_samples_per_subframe || length > self.samples_per_frame {
            return Err(invalid_data("Longueur de tuile WMA Lossless invalide"));
        }
        Ok(length)
    }

    /// Découpage de la trame en tuiles par canal ; `false` si abîmé.
    fn decode_tile_header(&mut self, reader: &mut Bits<'_>) -> io::Result<bool> {
        let channels = self.channels;
        let mut num_samples = [0usize; MAX_CHANNELS];
        let mut contains = [false; MAX_CHANNELS];
        let mut channels_for_subframe = channels;
        let mut min_channel_len = 0;
        for channel in &mut self.channel[..channels] {
            channel.num_subframes = 0;
        }
        let tile_aligned = reader.bit();
        let fixed_layout = self.max_num_subframes == 1 || tile_aligned;
        loop {
            let mut in_use = false;
            for c in 0..channels {
                contains[c] = if num_samples[c] == min_channel_len {
                    if fixed_layout
                        || channels_for_subframe == 1
                        || min_channel_len == self.samples_per_frame - self.min_samples_per_subframe
                    {
                        true
                    } else {
                        reader.bit()
                    }
                } else {
                    false
                };
                in_use |= contains[c];
            }
            if !in_use {
                return Ok(false);
            }
            let Ok(length) = self.subframe_length(reader, min_channel_len) else {
                return Ok(false);
            };
            min_channel_len += length;
            for c in 0..channels {
                let channel = &mut self.channel[c];
                if contains[c] {
                    if channel.num_subframes >= MAX_SUBFRAMES {
                        return Ok(false);
                    }
                    channel.subframe_len[channel.num_subframes] = length;
                    num_samples[c] += length;
                    channel.num_subframes += 1;
                    if num_samples[c] > self.samples_per_frame {
                        return Ok(false);
                    }
                } else if num_samples[c] <= min_channel_len {
                    if num_samples[c] < min_channel_len {
                        channels_for_subframe = 0;
                        min_channel_len = num_samples[c];
                    }
                    channels_for_subframe += 1;
                }
            }
            if min_channel_len >= self.samples_per_frame {
                break;
            }
        }
        Ok(true)
    }

    fn clear_codec_buffers(&mut self) {
        self.acfilter_coeffs = [0; 16];
        self.acfilter_prev = [[0; 16]; MAX_CHANNELS];
        self.mclms_coeffs.fill(0);
        self.mclms_coeffs_cur = [0; MAX_CHANNELS * MAX_CHANNELS];
        self.mclms_prev.fill(0);
        self.mclms_updates.fill(0);
        for c in 0..self.channels {
            for i in 0..self.cdlms_ttl[c] {
                let lms = &mut self.cdlms[c * MAX_LMS + i];
                lms.coefs.fill(0);
                lms.prev.fill(0);
                lms.prev16.fill(0);
                lms.updates.fill(0);
            }
            self.ave_sum[c] = 0;
        }
    }

    fn reset_codec(&mut self) {
        self.mclms_recent = self.mclms_order * self.channels;
        for c in 0..self.channels {
            for i in 0..self.cdlms_ttl[c] {
                let lms = &mut self.cdlms[c * MAX_LMS + i];
                lms.recent = lms.order;
            }
            self.channel[c].transient_counter = self.samples_per_frame;
        }
    }

    fn decode_ac_filter(&mut self, reader: &mut Bits<'_>) -> io::Result<()> {
        self.acfilter_order = reader.read(4) as usize + 1;
        self.acfilter_scaling = reader.read(4);
        for index in 0..self.acfilter_order {
            self.acfilter_coeffs[index] = (reader.read(self.acfilter_scaling) + 1) as i16;
        }
        Ok(())
    }

    fn decode_mclms(&mut self, reader: &mut Bits<'_>) -> io::Result<()> {
        self.mclms_order = (reader.read(4) as usize + 1) * 2;
        self.mclms_scaling = reader.read(4);
        if reader.bit() {
            let channels = self.channels;
            let coef_bits = reader.read(ceil_bits(self.mclms_scaling + 1)) + 2;
            for index in 0..self.mclms_order * channels * channels {
                self.mclms_coeffs[index] = reader.read(coef_bits) as i16;
            }
            for i in 0..channels {
                for c in 0..i {
                    self.mclms_coeffs_cur[i * channels + c] = reader.read(coef_bits) as i16;
                }
            }
        }
        Ok(())
    }

    /// Paramètres des cascades LMS ; `false` si un ordre dépasse la limite.
    fn decode_cdlms(&mut self, reader: &mut Bits<'_>) -> io::Result<bool> {
        let send_coefs = reader.bit();
        for c in 0..self.channels {
            let ttl = reader.read(3) as usize + 1;
            self.cdlms_ttl[c] = ttl;
            for i in 0..ttl {
                let order = (reader.read(7) as usize + 1) * 8;
                if order > MAX_ORDER {
                    self.cdlms[0].order = 0;
                    return Ok(false);
                }
                self.cdlms[c * MAX_LMS + i].order = order;
            }
            for i in 0..ttl {
                self.cdlms[c * MAX_LMS + i].scaling = reader.read(4);
            }
            if send_coefs {
                for i in 0..ttl {
                    let lms = &mut self.cdlms[c * MAX_LMS + i];
                    let coefsend = reader.read(ceil_bits(lms.order as u32)) as usize + 1;
                    let bitsend = reader.read(ceil_bits(lms.scaling + 1)) + 2;
                    let shift_left = 32 - bitsend;
                    let shift_right = 30 - lms.scaling;
                    for j in 0..coefsend {
                        let value = reader.read(bitsend);
                        // Décalages non signés, puis troncature sur 16 bits (comme la référence).
                        let value = (value.wrapping_shl(shift_left)).wrapping_shr(shift_right);
                        if let Some(slot) = lms.coefs.get_mut(j) {
                            *slot = value as i16;
                        }
                    }
                }
            }
            for i in 0..ttl {
                let lms = &mut self.cdlms[c * MAX_LMS + i];
                let order = lms.order;
                lms.coefs[order..(order + 8).min(MAX_ORDER + 8)].fill(0);
            }
        }
        Ok(true)
    }

    /// Résidus d'un canal : premier échantillon brut (tuile repère), puis codes de Rice
    /// à paramètre adapté par moyenne glissante.
    fn decode_channel_residues(
        &mut self,
        reader: &mut Bits<'_>,
        c: usize,
        tile_size: usize,
    ) -> io::Result<()> {
        let mut transient = reader.bit();
        if transient {
            let position = reader.read(log2(tile_size as u32));
            if position != 0 {
                transient = false;
            }
            let counter = &mut self.channel[c].transient_counter;
            *counter = (*counter).max(self.samples_per_frame / 2);
        }
        let _ = transient;
        let movave = self.movave_scaling;
        let mut index = 0;
        if self.seekable_tile {
            let mean = reader.read(self.bits_per_sample);
            self.ave_sum[c] = mean.wrapping_shl(movave + 1);
            let width = self.bits_per_sample + u32::from(self.do_inter_ch_decorr);
            self.residues[c][0] = reader.signed(width);
            index = 1;
        }
        let mut ave_sum = self.ave_sum[c];
        let residues = &mut self.residues[c];
        while index < tile_size {
            // Quotient unaire : suite de 1 terminée par un 0 ; la référence abandonne le canal
            // dès qu'un 1 est lu sans bit restant.
            let mut quotient = 0u32;
            let window = reader.window();
            let ones = window.leading_ones() as usize;
            if ones < 56 && reader.pos + ones < reader.size {
                reader.skip(ones + 1);
                quotient = ones as u32;
            } else {
                while reader.bit() {
                    quotient = quotient.wrapping_add(1);
                    if reader.remaining() <= 0 {
                        self.ave_sum[c] = ave_sum;
                        return Ok(());
                    }
                }
            }
            if quotient >= 32 {
                let width = reader.read(5) + 1;
                quotient = quotient.wrapping_add(reader.read(width));
            }
            let mean = (ave_sum.wrapping_add(1 << movave)) >> (movave + 1);
            let residue = if mean <= 1 {
                quotient
            } else {
                let width = ceil_log2(mean);
                let rest = reader.read(width);
                quotient.wrapping_shl(width).wrapping_add(rest)
            };
            ave_sum = residue.wrapping_add(ave_sum).wrapping_sub(ave_sum >> movave);
            residues[index] = ((residue >> 1) ^ (residue & 1).wrapping_neg()) as i32;
            index += 1;
        }
        self.ave_sum[c] = ave_sum;
        Ok(())
    }

    fn set_update_speed(&mut self, c: usize, speed: i16) {
        if self.update_speed[c] != speed {
            for i in (0..self.cdlms_ttl[c]).rev() {
                let lms = &mut self.cdlms[c * MAX_LMS + i];
                let from = if self.v3_rtm { lms.recent } else { 0 };
                for value in &mut lms.updates[from..from + lms.order] {
                    *value = if speed == 16 { value.wrapping_mul(2) } else { *value / 2 };
                }
            }
        }
        self.update_speed[c] = speed;
    }

    /// Filtres LMS en cascade d'un canal, du dernier au premier.
    fn revert_cdlms(&mut self, c: usize, tile_size: usize) {
        let range = 1i32 << (self.bits_per_sample - 1);
        let speed = i32::from(self.update_speed[c]);
        let narrow = self.bits_per_sample == 16;
        let residues = &mut self.residues[c];
        for i in (0..self.cdlms_ttl[c]).rev() {
            let lms = &mut self.cdlms[c * MAX_LMS + i];
            let order = lms.order;
            if order == 0 {
                continue;
            }
            let scaling = lms.scaling;
            for value in &mut residues[..tile_size] {
                let residue = *value;
                let recent = lms.recent;
                let mul = sign(residue) as i16;
                let coefs = &mut lms.coefs[..order];
                let updates = &lms.updates[recent..recent + order];
                let sum = if narrow {
                    madd(coefs, &lms.prev16[recent..recent + order], updates, mul)
                } else {
                    madd(coefs, &lms.prev[recent..recent + order], updates, mul)
                };
                let pred = ((1u32 << scaling) >> 1).wrapping_add(sum as u32);
                let input = residue.wrapping_add((pred as i32) >> scaling);
                // Mise à jour de l'historique.
                let mut recent = lms.recent;
                if recent > 0 {
                    recent -= 1;
                } else {
                    if narrow {
                        lms.prev16.copy_within(0..order, order);
                    } else {
                        lms.prev.copy_within(0..order, order);
                    }
                    lms.updates.copy_within(0..order, order);
                    recent = order - 1;
                }
                let clipped = input.clamp(-range, range - 1);
                if narrow {
                    lms.prev16[recent] = clipped as i16;
                } else {
                    lms.prev[recent] = clipped;
                }
                lms.updates[recent] = (sign(input) * speed) as i16;
                lms.updates[recent + (order >> 4)] >>= 2;
                lms.updates[recent + (order >> 3)] >>= 1;
                lms.recent = recent;
                *value = input;
            }
        }
    }

    fn revert_mclms(&mut self, tile_size: usize) {
        let channels = self.channels;
        let order = self.mclms_order;
        let span = order * channels;
        let range = 1i32 << (self.bits_per_sample - 1);
        let mut pred = [0i32; MAX_CHANNELS];
        for index in 0..tile_size {
            for c in 0..channels {
                pred[c] = 0;
                if !self.is_channel_coded[c] {
                    continue;
                }
                let mut sum = 0i32;
                let recent = self.mclms_recent;
                for i in 0..span {
                    sum = sum.wrapping_add(
                        self.mclms_prev[i + recent].wrapping_mul(i32::from(self.mclms_coeffs[i + span * c])),
                    );
                }
                for i in 0..c {
                    sum = sum.wrapping_add(
                        self.residues[i][index].wrapping_mul(i32::from(self.mclms_coeffs_cur[i + channels * c])),
                    );
                }
                sum = sum.wrapping_add(((1u32 << self.mclms_scaling) >> 1) as i32);
                pred[c] = sum >> self.mclms_scaling;
                self.residues[c][index] = self.residues[c][index].wrapping_add(pred[c]);
            }
            for c in 0..channels {
                let error = self.residues[c][index].wrapping_sub(pred[c]);
                if error == 0 {
                    continue;
                }
                let recent = self.mclms_recent;
                for i in 0..span {
                    let update = self.mclms_updates[recent + i] as i16;
                    let coef = &mut self.mclms_coeffs[i + c * span];
                    *coef = if error > 0 { coef.wrapping_add(update) } else { coef.wrapping_sub(update) };
                }
                for j in 0..c {
                    let step = sign(self.residues[j][index]) as i16;
                    let coef = &mut self.mclms_coeffs_cur[c * channels + j];
                    *coef = if error > 0 { coef.wrapping_add(step) } else { coef.wrapping_sub(step) };
                }
            }
            for c in (0..channels).rev() {
                if self.mclms_recent == 0 {
                    break;
                }
                self.mclms_recent -= 1;
                let value = self.residues[c][index];
                self.mclms_prev[self.mclms_recent] = value.clamp(-range, range - 1);
                self.mclms_updates[self.mclms_recent] = sign(value);
            }
            if self.mclms_recent == 0 {
                self.mclms_prev.copy_within(0..span, span);
                self.mclms_updates.copy_within(0..span, span);
                self.mclms_recent = span;
            }
        }
    }

    fn revert_inter_channel(&mut self, tile_size: usize) {
        if self.channels != 2 || !(self.is_channel_coded[0] || self.is_channel_coded[1]) {
            return;
        }
        let (left, right) = self.residues.split_at_mut(1);
        for (a, b) in left[0][..tile_size].iter_mut().zip(&mut right[0][..tile_size]) {
            *a = a.wrapping_sub(*b >> 1);
            *b = b.wrapping_add(*a);
        }
    }

    fn revert_acfilter(&mut self, tile_size: usize) {
        let order = self.acfilter_order;
        let scaling = self.acfilter_scaling;
        let coeffs = self.acfilter_coeffs;
        for c in 0..self.channels {
            let prev = &mut self.acfilter_prev[c];
            let residues = &mut self.residues[c];
            for i in 0..order {
                let mut pred = 0i32;
                for (j, &coef) in coeffs[..order].iter().enumerate() {
                    let value = if i <= j { prev[j - i] } else { residues[i - j - 1] };
                    pred = pred.wrapping_add(i32::from(coef).wrapping_mul(value));
                }
                residues[i] = residues[i].wrapping_add(pred >> scaling);
            }
            for i in order..tile_size {
                let mut pred = 0i32;
                for (j, &coef) in coeffs[..order].iter().enumerate() {
                    pred = pred.wrapping_add(i32::from(coef).wrapping_mul(residues[i - j - 1]));
                }
                residues[i] = residues[i].wrapping_add(pred >> scaling);
            }
            for j in (0..order).rev() {
                prev[j] = if tile_size <= j {
                    prev[j - tile_size]
                } else {
                    residues[tile_size - j - 1]
                };
            }
        }
    }

    /// Décode la tuile suivante ; `false` si la trame est abîmée.
    fn decode_subframe(&mut self, reader: &mut Bits<'_>) -> io::Result<bool> {
        let channels = self.channels;
        let mut offset = self.samples_per_frame;
        let mut subframe_len = self.samples_per_frame;
        let mut total = self.samples_per_frame * channels;
        for channel in &self.channel[..channels] {
            if offset > channel.decoded_samples {
                offset = channel.decoded_samples;
                subframe_len = channel.subframe_len.get(channel.cur_subframe).copied().unwrap_or(0);
            }
        }
        let mut selected = [0usize; MAX_CHANNELS];
        let mut count = 0;
        for (c, channel) in self.channel[..channels].iter_mut().enumerate() {
            total = total.wrapping_sub(channel.decoded_samples);
            let length = channel.subframe_len.get(channel.cur_subframe).copied().unwrap_or(0);
            if offset == channel.decoded_samples && subframe_len == length {
                total = total.wrapping_sub(length);
                channel.decoded_samples += length;
                selected[count] = c;
                count += 1;
            }
        }
        if total == 0 {
            self.parsed_all_subframes = true;
        }
        if subframe_len > BLOCK_MAX_SIZE {
            return Ok(false);
        }

        self.seekable_tile = reader.bit();
        if self.seekable_tile {
            self.clear_codec_buffers();
            if reader.bit() {
                return Ok(false); // Codage arithmétique : non géré par la référence.
            }
            self.do_ac_filter = reader.bit();
            self.do_inter_ch_decorr = reader.bit();
            self.do_mclms = reader.bit();
            if self.do_ac_filter {
                self.decode_ac_filter(reader)?;
            }
            if self.do_mclms {
                self.decode_mclms(reader)?;
            }
            if !self.decode_cdlms(reader)? {
                return Ok(false);
            }
            self.movave_scaling = reader.read(3);
            self.quant_stepsize = reader.read(8) + 1;
            self.reset_codec();
        }
        let raw_pcm = reader.bit();
        if !raw_pcm && self.cdlms[0].order == 0 {
            return Ok(false); // En attente d'une tuile repère.
        }
        self.is_channel_coded[..channels].fill(true);
        if !raw_pcm {
            for c in 0..channels {
                self.is_channel_coded[c] = reader.bit();
            }
            if self.v3_rtm && reader.bit() {
                // Coefficients LPC lus mais non appliqués, comme la référence.
                let order = reader.read(5) + 1;
                let scaling = reader.read(4);
                let intbits = reader.read(3) + 1;
                for _ in 0..channels as u32 * order {
                    reader.read(scaling + intbits);
                }
            }
        }
        if reader.remaining() < 1 {
            return Ok(false);
        }
        let padding = if reader.bit() { reader.read(5) } else { 0 };
        if raw_pcm {
            if self.bits_per_sample <= padding {
                return Ok(false);
            }
            let width = self.bits_per_sample - padding;
            if self.counting {
                reader.skip(width as usize * channels * subframe_len);
            } else {
                for c in 0..channels {
                    for j in 0..subframe_len {
                        self.residues[c][j] = reader.signed(width);
                    }
                }
            }
        } else if self.counting {
            // Comptage : seuls les résidus déterminent la fin de la tuile.
            if self.bits_per_sample < padding {
                return Ok(false);
            }
            for c in 0..channels {
                if self.is_channel_coded[c] {
                    self.decode_channel_residues(reader, c, subframe_len)?;
                }
            }
        } else {
            if self.bits_per_sample < padding {
                return Ok(false);
            }
            for c in 0..channels {
                if self.is_channel_coded[c] {
                    self.decode_channel_residues(reader, c, subframe_len)?;
                    self.set_update_speed(c, if self.seekable_tile { 16 } else { 8 });
                    self.revert_cdlms(c, subframe_len);
                } else {
                    self.residues[c][..subframe_len].fill(0);
                }
            }
            if self.do_mclms {
                self.revert_mclms(subframe_len);
            }
            if self.do_inter_ch_decorr {
                self.revert_inter_channel(subframe_len);
            }
            if self.do_ac_filter {
                self.revert_acfilter(subframe_len);
            }
            if self.quant_stepsize != 1 {
                let step = self.quant_stepsize as i32;
                for residues in &mut self.residues {
                    for value in &mut residues[..subframe_len] {
                        *value = value.wrapping_mul(step);
                    }
                }
            }
        }

        // Écriture des échantillons des canaux de la tuile.
        for &c in &selected[..count] {
            if self.counting {
                break;
            }
            let channel = &mut self.channel[c];
            let length = channel.subframe_len.get(channel.cur_subframe).copied().unwrap_or(0);
            let write = channel.write;
            let plane = &mut self.planes[c];
            let length = length.min(plane.len().saturating_sub(write));
            for (out, &value) in plane[write..write + length].iter_mut().zip(&self.residues[c]) {
                *out = if self.bits_per_sample == 16 {
                    i32::from(i32::from(value as i16).wrapping_mul(1i32.wrapping_shl(padding)) as i16)
                } else {
                    (value.wrapping_mul(256i32.wrapping_shl(padding))) >> 8
                };
            }
            channel.write += length;
        }
        for &c in &selected[..count] {
            let channel = &mut self.channel[c];
            if channel.cur_subframe >= channel.num_subframes {
                return Ok(false);
            }
            channel.cur_subframe += 1;
        }
        Ok(true)
    }

    /// Traite un paquet comme les appels successifs de la boucle de décodage de la référence
    /// sur le reste du paquet ; un paquet vide vide la réserve (fin du flux). Rend les
    /// échantillons produits.
    fn run(&mut self, packet: &[u8]) -> usize {
        self.out_len = 0;
        if packet.is_empty() {
            self.packet_done = false;
            while self.num_saved_bits > self.gb_pos {
                let end = self.decode_frame();
                if end == FrameEnd::Last {
                    self.num_saved_bits = 0;
                }
                if self.frame_samples == 0 {
                    break;
                }
                self.emit_frame();
            }
            return self.out_len;
        }
        // Appels successifs sur le reste du paquet, comme la boucle de décodage de la référence.
        let mut offset = 0;
        let mut idle = 0;
        while offset < packet.len() {
            let result = self.decode_packet(&packet[offset..]);
            let produced = self.frame_samples > 0;
            self.emit_frame();
            match result {
                Err(()) => break,
                Ok(consumed) => {
                    if consumed == 0 && !produced {
                        idle += 1;
                        if idle > 4 {
                            break;
                        }
                    } else {
                        idle = 0;
                    }
                    offset += consumed;
                }
            }
        }
        self.out_len
    }

    /// Mode comptage, sur une instance dédiée recevant tous les paquets dans l'ordre puis un
    /// paquet vide : échantillons que `decode` rendrait pour ce paquet en décodage continu.
    /// Mêmes paquets, réserve et trames, mais tuiles seulement parcourues (résidus lus,
    /// ni filtres ni sortie). Ne jamais mélanger avec `decode` sur la même instance.
    pub(crate) fn count_packet(&mut self, packet: &[u8]) -> Option<u64> {
        self.counting = true;
        Some(self.run(packet) as u64)
    }

    fn block(&self) -> AudioBlock<'_> {
        AudioBlock {
            spec: self.spec,
            frames: self.out_len,
            planes: AudioPlanes::Int(&self.planes),
        }
    }
}

/// Produit scalaire des coefficients et de l'historique, puis mise à jour des coefficients
/// par le signe du résidu (sommes modulo 2^32, donc dans n'importe quel ordre). Les ordres
/// sont multiples de 8 : paquets de huit valeurs, vectorisés par le compilateur.
#[inline(always)]
fn madd<T: Copy + Into<i32>>(coefs: &mut [i16], prev: &[T], updates: &[i16], mul: i16) -> i32 {
    let mut lanes = [0i32; 8];
    let mut coef_chunks = coefs.chunks_exact_mut(8);
    let mut prev_chunks = prev.chunks_exact(8);
    let mut update_chunks = updates.chunks_exact(8);
    for ((coef, prev), update) in (&mut coef_chunks).zip(&mut prev_chunks).zip(&mut update_chunks) {
        for k in 0..8 {
            lanes[k] = lanes[k].wrapping_add(i32::from(coef[k]).wrapping_mul(prev[k].into()));
            coef[k] = coef[k].wrapping_add(mul.wrapping_mul(update[k]));
        }
    }
    let mut sum = lanes.iter().fold(0i32, |sum, &lane| sum.wrapping_add(lane));
    let tail = coef_chunks.into_remainder().iter_mut().zip(prev_chunks.remainder()).zip(update_chunks.remainder());
    for ((coef, &prev), &update) in tail {
        sum = sum.wrapping_add(i32::from(*coef).wrapping_mul(prev.into()));
        *coef = coef.wrapping_add(mul.wrapping_mul(update));
    }
    sum
}

/// Bits nécessaires pour coder les valeurs 0 à `value - 1` (log2 arrondi au-dessus).
fn ceil_bits(value: u32) -> u32 {
    let bits = log2(value);
    if (1u32 << bits) < value { bits + 1 } else { bits }
}

impl PacketDecoder for WmaLosslessDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Un paquet vide signale la fin du flux : les trames encore en réserve sont rendues.
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        self.run(packet);
        Ok(self.block())
    }

    fn reset(&mut self) {
        self.packet_loss = true;
        self.packet_done = false;
        self.num_saved_bits = 0;
        self.frame_offset = 0;
        self.cdlms[0].order = 0;
        self.put_bits = 0;
        self.out_len = 0;
    }
}

#[cfg(test)]
#[path = "wma_lossless_decoder_tests.rs"]
mod tests;
