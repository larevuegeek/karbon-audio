//! Extension X96 (ETSI TS 102 114, 6.2) : la bande 24–48 kHz d'un Core à 48 kHz, codée en 64
//! sous-bandes (les 32 basses complètent le Core) dans la trame Core ou dans le sous-flux
//! d'extension. Syntaxe du Core : prédiction ADPCM, allocation différentielle (Huffman des
//! index de quantification), facteurs d'échelle, intensité conjointe ; une sous-bande sans
//! bits mais de facteur d'échelle non négligeable est remplie d'un bruit pseudo-aléatoire,
//! générateur congruentiel du décodeur de référence. La synthèse à 64 bandes double la
//! fréquence de sortie (`dts_qmf_fixed`).

use super::dts_core::{
    ADPCM_ORDER, ChannelCoding, CoreDecoder, MAX_BLOCKS, MAX_CHANNELS, clip, dequantizer,
    extract_audio, joint_scale, round_shift, scale_factor,
};
use super::dts_crc::CrcKind;
use super::dts_exss::reader_at;
use super::dts_header::{BLOCKS_PER_SUBSUBFRAME, CoreHeader};
use super::dts_huffman::{HUFFMAN_BOOKS, HuffmanBooks};
use super::dts_tables::{LOSSLESS_STEP, LOSSY_STEP};
use super::dts_vq_tables::{ADPCM_VQ, HIGH_FREQUENCY_VQ};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

pub(super) const X96_SYNC: u32 = 0x1D95_F262;
pub(super) const X96_SUBBANDS: usize = 64;
const BAND_LEN: usize = ADPCM_ORDER + MAX_BLOCKS;
const MAX_CHSETS: usize = 4;

/// Paramètres X96 d'un canal pour la trame.
#[derive(Clone, Copy)]
struct X96Channel {
    subbands: usize,
    joint: usize,
    scale_book: usize,
    allocation_book: usize,
    coding: ChannelCoding,
    prediction: [bool; X96_SUBBANDS],
    predictor: [u16; X96_SUBBANDS],
    abits: [u8; X96_SUBBANDS],
    scales: [i32; X96_SUBBANDS],
    joint_scales: [i32; X96_SUBBANDS],
}

impl Default for X96Channel {
    fn default() -> Self {
        Self {
            subbands: 0,
            joint: 0,
            scale_book: 0,
            allocation_book: 0,
            coding: ChannelCoding::default(),
            prediction: [false; X96_SUBBANDS],
            predictor: [0; X96_SUBBANDS],
            abits: [0; X96_SUBBANDS],
            scales: [0; X96_SUBBANDS],
            joint_scales: [0; X96_SUBBANDS],
        }
    }
}

/// État X96 : échantillons des 64 sous-bandes `[canal][bande][historique ADPCM + blocs]`.
pub(super) struct X96State {
    samples: Vec<i32>,
    channels_state: [X96Channel; MAX_CHANNELS],
    /// Canaux couverts par l'X96 dans la trame courante.
    pub channels: usize,
    revision: u32,
    high_resolution: bool,
    first_band: usize,
    random: u32,
}

#[inline(always)]
fn x96_offset(channel: usize, band: usize) -> usize {
    (channel * X96_SUBBANDS + band) * BAND_LEN + ADPCM_ORDER
}

impl X96State {
    pub(super) fn new() -> Self {
        Self {
            samples: Vec::new(),
            channels_state: [X96Channel::default(); MAX_CHANNELS],
            channels: 0,
            revision: 0,
            high_resolution: false,
            first_band: 0,
            random: 1,
        }
    }

    /// Oublie l'historique ADPCM (déplacement) ; le générateur de bruit continue.
    pub(super) fn reset(&mut self) {
        self.samples.fill(0);
        self.channels = 0;
    }

    /// Nouveau départ du flux : générateur de bruit à son état initial.
    pub(super) fn restart(&mut self) {
        self.reset();
        self.random = 1;
    }

    /// Échantillon `index` de la sous-bande X96 `band` du canal.
    #[inline(always)]
    pub(super) fn sample(&self, channel: usize, band: usize, index: usize) -> i32 {
        self.samples[x96_offset(channel, band) + index]
    }

    /// Échantillons (hors historique) de la sous-bande X96 `band` du canal.
    #[inline(always)]
    pub(super) fn band(&self, channel: usize, band: usize) -> &[i32] {
        let offset = x96_offset(channel, band);
        &self.samples[offset..offset + MAX_BLOCKS]
    }

    fn prepare(&mut self, predictor_history: bool) {
        if self.samples.is_empty() {
            self.samples = vec![0; MAX_CHANNELS * X96_SUBBANDS * BAND_LEN];
        }
        if !predictor_history {
            for channel in 0..MAX_CHANNELS {
                for band in 0..X96_SUBBANDS {
                    let offset = x96_offset(channel, band);
                    self.samples[offset - ADPCM_ORDER..offset].fill(0);
                }
            }
        }
    }

    /// Nombre pseudo-aléatoire dans [−2^30, 2^30[ (congruence linéaire ISO C modifiée).
    fn next_random(&mut self) -> i32 {
        self.random = self.random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (self.random & 0x7FFF_FFFF) as i32 - 0x4000_0000
    }
}

/// Cherche l'X96 d'une trame Core depuis la fin : la distance à la fin de trame doit égaler
/// la taille annoncée (12 bits). Renvoie la position (en bits) après synchronisation et taille.
pub(super) fn find_core_x96(frame: &[u8], first_word: usize) -> Option<usize> {
    let word = |position: usize| {
        frame
            .get(position * 4..position * 4 + 4)
            .map_or(0, |bytes| {
                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            })
    };
    let last = (frame.len() / 4).checked_sub(1)?;
    let mut next = 0;
    for position in (first_word..=last).rev() {
        let current = word(position);
        if current == X96_SYNC {
            let size = (next >> 20) as usize + 1;
            if size >= 96 && size == frame.len() - position * 4 {
                return Some(position * 32 + 44);
            }
        }
        next = current;
    }
    None
}

impl CoreDecoder {
    /// X96 de la trame Core : le lecteur est placé après la synchronisation et la taille.
    pub(super) fn decode_core_x96(
        &mut self,
        frame: &[u8],
        start: usize,
        header: &CoreHeader,
    ) -> io::Result<()> {
        let mut reader = reader_at(frame, start)?;
        let revision = reader.read_bits(4)?;
        if !(1..=8).contains(&revision) {
            return Err(invalid_data("Révision X96 invalide"));
        }
        self.x96.revision = revision;
        self.x96.channels = 0;
        self.x96.prepare(header.predictor_history);
        let channels = self.channels();
        self.decode_x96_channels(&mut reader, header, 0, channels, None)?;
        self.x96.channels = channels;
        Ok(())
    }

    /// X96 du sous-flux d'extension.
    pub(super) fn decode_exss_x96(&mut self, data: &[u8], header: &CoreHeader) -> io::Result<()> {
        let mut reader = BitReader::new(data);
        if reader.read_bits(32)? != X96_SYNC {
            return Err(invalid_data("Synchronisation X96 absente"));
        }
        let header_size = reader.read_bits(6)? as usize + 1;
        let revision = reader.read_bits(4)?;
        if !(1..=8).contains(&revision) {
            return Err(invalid_data("Révision X96 invalide"));
        }
        self.x96.revision = revision;
        let chset_crc = reader.read_bit()?;
        let chsets = reader.read_bits(2)? as usize + 1;
        let mut sizes = [0usize; MAX_CHSETS];
        for size in &mut sizes[..chsets] {
            *size = reader.read_bits(12)? as usize + 1;
        }
        let mut counts = [0usize; MAX_CHSETS];
        for count in &mut counts[..chsets] {
            *count = reader.read_bits(3)? as usize + 1;
        }
        if reader.position() > header_size * 8 {
            return Err(invalid_data("En-tête X96 tronqué"));
        }
        if !self
            .crc
            .accept_range(CrcKind::X96Header, data, 32, header_size * 8)
        {
            return Err(invalid_data("CRC de l'en-tête X96 invalide"));
        }
        self.x96.prepare(header.predictor_history);
        self.x96.channels = 0;
        let mut position = header_size * 8;
        let mut base = 0;
        for chset in 0..chsets {
            let end = base + counts[chset];
            if end <= self.channels() {
                // CRC facultatif de l'en-tête d'ensemble, de sa taille (7 bits) à son CRC.
                if chset_crc && self.crc.wanted(CrcKind::X96ChannelSet) {
                    let size = reader_at(data, position)?.read_bits(7)? as usize + 1;
                    let end = position + size * 8;
                    if !self
                        .crc
                        .accept_range(CrcKind::X96ChannelSet, data, position, end)
                    {
                        return Err(invalid_data("CRC d'en-tête d'ensemble X96 invalide"));
                    }
                }
                let mut reader = reader_at(data, position)?;
                self.decode_x96_channels(&mut reader, header, base, end, Some(sizes[chset]))?;
                self.x96.channels = end;
                if reader.position() > sizes[chset] * 8 {
                    return Err(invalid_data("Ensemble X96 tronqué"));
                }
            }
            base = end;
            position += sizes[chset] * 8;
        }
        Ok(())
    }

    /// Canaux `first..end` : en-tête de codage, puis sous-trames. `chset` : ensemble du
    /// sous-flux d'extension (en-tête de taille annoncée).
    fn decode_x96_channels(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        first: usize,
        end: usize,
        chset: Option<usize>,
    ) -> io::Result<()> {
        let books = &*HUFFMAN_BOOKS;
        self.read_x96_coding_header(reader, header, first, end, chset.is_some())?;
        let mut position = 0;
        for subframe in 0..self.subframes {
            self.read_x96_side_information(reader, header, books, first, end)?;
            position =
                self.read_x96_audio(reader, header, books, first, end, subframe, position)?;
        }
        if position != header.blocks {
            return Err(invalid_data("Sous-trames X96 incomplètes"));
        }
        // Historique ADPCM des bandes codées ; les autres sont effacées.
        let blocks = header.blocks;
        let first_band = self.x96.first_band;
        for channel in first..end {
            let state = &self.x96.channels_state[channel];
            let mut active = state.subbands;
            if state.joint > 0 {
                active = active.max(self.x96.channels_state[state.joint - 1].subbands);
            }
            for band in 0..X96_SUBBANDS {
                let offset = x96_offset(channel, band);
                if band >= first_band && band < active {
                    self.x96.samples.copy_within(
                        offset + blocks - ADPCM_ORDER..offset + blocks,
                        offset - ADPCM_ORDER,
                    );
                } else {
                    self.x96.samples[offset - ADPCM_ORDER..offset + blocks].fill(0);
                }
            }
        }
        Ok(())
    }

    fn read_x96_coding_header(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        first: usize,
        end: usize,
        exss: bool,
    ) -> io::Result<()> {
        let start = reader.position();
        let mut header_end = None;
        if exss {
            header_end = Some(start + (reader.read_bits(7)? as usize + 1) * 8);
        }
        self.x96.high_resolution = reader.read_bit()?;
        self.x96.first_band = if self.x96.revision < 8 {
            let band = reader.read_bits(5)? as usize;
            if band > 27 {
                return Err(invalid_data("Première sous-bande X96 invalide"));
            }
            band
        } else {
            32
        };
        for channel in first..end {
            let subbands = reader.read_bits(6)? as usize + 1;
            if subbands < 32 {
                return Err(invalid_data("Sous-bandes X96 actives invalides"));
            }
            self.x96.channels_state[channel].subbands = subbands;
        }
        for channel in first..end {
            let mut joint = reader.read_bits(3)? as usize;
            if joint > 0 && first > 0 {
                joint += first - 1;
            }
            if joint > end {
                return Err(invalid_data("Intensité conjointe X96 invalide"));
            }
            self.x96.channels_state[channel].joint = joint;
        }
        for channel in first..end {
            let book = reader.read_bits(3)? as usize;
            if book >= 6 {
                return Err(invalid_data("Code des facteurs d'échelle X96 invalide"));
            }
            self.x96.channels_state[channel].scale_book = book;
        }
        for channel in first..end {
            self.x96.channels_state[channel].allocation_book = reader.read_bits(3)? as usize;
        }
        const SELECT_BITS: [u32; 10] = [1, 2, 2, 2, 2, 3, 3, 3, 3, 3];
        let books = 6 + 4 * usize::from(self.x96.high_resolution);
        for (index, &bits) in SELECT_BITS.iter().enumerate().take(books) {
            for channel in first..end {
                self.x96.channels_state[channel].coding.select[index] =
                    reader.read_bits(bits)? as u8;
            }
        }
        match header_end {
            Some(end) => {
                let position = reader.position();
                if position > end {
                    return Err(invalid_data("En-tête d'ensemble X96 tronqué"));
                }
                reader.skip_bits(end - position)?;
            }
            None if header.crc_present => {
                reader.read_bits(16)?;
            }
            None => {}
        }
        Ok(())
    }

    fn read_x96_side_information(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        books: &HuffmanBooks,
        first: usize,
        end: usize,
    ) -> io::Result<()> {
        let first_band = self.x96.first_band;
        let high = usize::from(self.x96.high_resolution);
        for channel in first..end {
            let state = &mut self.x96.channels_state[channel];
            for band in first_band..state.subbands {
                state.prediction[band] = reader.read_bit()?;
            }
        }
        for channel in first..end {
            let state = &mut self.x96.channels_state[channel];
            for band in first_band..state.subbands {
                if state.prediction[band] {
                    state.predictor[band] = reader.read_bits(12)? as u16;
                }
            }
        }
        for channel in first..end {
            let state = &mut self.x96.channels_state[channel];
            let book = state.allocation_book;
            let mut abits = 0i32;
            for band in first_band..state.subbands {
                // Différences d'allocation codées par les codes des index à 17 ou 33 niveaux.
                if book < 7 {
                    abits += books.quant_index[5 + 2 * high][book].decode(reader)?;
                } else {
                    abits = reader.read_bits(3 + high as u32)? as i32;
                }
                if !(0..=7 + 8 * high as i32).contains(&abits) {
                    return Err(invalid_data("Allocation X96 invalide"));
                }
                state.abits[band] = abits as u8;
            }
        }
        for channel in first..end {
            let state = &mut self.x96.channels_state[channel];
            let book = state.scale_book;
            let mut index = 0i32;
            for band in first_band..state.subbands {
                if book < 5 {
                    index += books.scale_factor[book].decode(reader)?;
                } else {
                    index = reader.read_bits(book as u32 + 1)? as i32;
                }
                state.scales[band] = scale_factor(book, index)?;
            }
        }
        let mut joint_books = [0usize; MAX_CHANNELS];
        for channel in first..end {
            if self.x96.channels_state[channel].joint > 0 {
                let book = reader.read_bits(3)? as usize;
                if book == 7 {
                    return Err(invalid_data("Code d'intensité conjointe X96 invalide"));
                }
                joint_books[channel] = book;
            }
        }
        for channel in first..end {
            let joint = self.x96.channels_state[channel].joint;
            if joint == 0 {
                continue;
            }
            let book = joint_books[channel];
            let from = self.x96.channels_state[channel].subbands;
            let to = self.x96.channels_state[joint - 1].subbands;
            for band in from..to {
                let code = if book < 5 {
                    books.scale_factor[book].decode(reader)?
                } else {
                    reader.read_bits(book as u32 + 1)? as i32
                };
                let index = code + 64;
                if !(0..129).contains(&index) {
                    return Err(invalid_data("Facteur d'intensité conjointe X96 invalide"));
                }
                self.x96.channels_state[channel].joint_scales[band] = joint_scale(index as usize);
            }
        }
        if header.crc_present {
            reader.read_bits(16)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_x96_audio(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        books: &HuffmanBooks,
        first: usize,
        end: usize,
        subframe: usize,
        position: usize,
    ) -> io::Result<usize> {
        let subsubframes = self.subsubframes[subframe];
        let samples = subsubframes * BLOCKS_PER_SUBSUBFRAME;
        if position + samples > header.blocks {
            return Err(invalid_data("Sous-trames X96 trop longues"));
        }
        let first_band = self.x96.first_band;
        let x96 = &mut self.x96;
        // Sous-bandes sans bits (bruit) ou codées en VQ (16 échantillons par vecteur).
        for channel in first..end {
            for band in first_band..x96.channels_state[channel].subbands {
                let scale = x96.channels_state[channel].scales[band];
                let offset = x96_offset(channel, band) + position;
                match x96.channels_state[channel].abits[band] {
                    0 => {
                        if scale <= 1 {
                            x96.samples[offset..offset + samples].fill(0);
                        } else {
                            for index in 0..samples {
                                let noise = x96.next_random();
                                x96.samples[offset + index] = super::dts_qmf_fixed::norm(
                                    i64::from(noise) * i64::from(scale),
                                    31,
                                );
                            }
                        }
                    }
                    1 => {
                        for vector in 0..subsubframes.div_ceil(2) {
                            let codebook = &HIGH_FREQUENCY_VQ[reader.read_bits(10)? as usize];
                            let count = (samples - vector * 16).min(16);
                            for index in 0..count {
                                let value = i64::from(codebook[index]) * i64::from(scale);
                                x96.samples[offset + vector * 16 + index] = clip((value + 8) >> 4);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let steps: &[u32; 27] = if header.lossless {
            &LOSSLESS_STEP
        } else {
            &LOSSY_STEP
        };
        for subsubframe in 0..subsubframes {
            let at = position + subsubframe * BLOCKS_PER_SUBSUBFRAME;
            for channel in first..end {
                let state = x96.channels_state[channel];
                for band in first_band..state.subbands {
                    let abits = usize::from(state.abits[band]).saturating_sub(1);
                    if abits < 1 {
                        continue;
                    }
                    let mut values = [0i32; BLOCKS_PER_SUBSUBFRAME];
                    extract_audio(reader, books, &state.coding, abits, &mut values)?;
                    let (factor, shift) = dequantizer(steps[abits], state.scales[band]);
                    let offset = x96_offset(channel, band) + at;
                    for (sample, &value) in x96.samples[offset..offset + BLOCKS_PER_SUBSUBFRAME]
                        .iter_mut()
                        .zip(&values)
                    {
                        *sample = clip(round_shift(i64::from(value) * factor, shift));
                    }
                }
            }
            if (subsubframe == subsubframes - 1 || header.dsync_per_subsubframe)
                && reader.read_bits(16)? != 0xFFFF
            {
                return Err(invalid_data("Mot DSYNC X96 invalide"));
            }
        }
        for channel in first..end {
            let state = x96.channels_state[channel];
            for band in first_band..state.subbands {
                if !state.prediction[band] {
                    continue;
                }
                let coefficients = ADPCM_VQ[usize::from(state.predictor[band])].map(i64::from);
                let offset = x96_offset(channel, band) + position;
                let band_samples = &mut x96.samples[offset - ADPCM_ORDER..offset + samples];
                for index in ADPCM_ORDER..ADPCM_ORDER + samples {
                    let sum = coefficients[0] * i64::from(band_samples[index - 1])
                        + coefficients[1] * i64::from(band_samples[index - 2])
                        + coefficients[2] * i64::from(band_samples[index - 3])
                        + coefficients[3] * i64::from(band_samples[index - 4]);
                    let prediction = clip(round_shift(sum, 13));
                    band_samples[index] =
                        clip(i64::from(band_samples[index]) + i64::from(prediction));
                }
            }
        }
        for channel in first..end {
            let state = x96.channels_state[channel];
            if state.joint == 0 {
                continue;
            }
            let source = state.joint - 1;
            for band in state.subbands..x96.channels_state[source].subbands {
                let scale = i64::from(state.joint_scales[band]);
                let from = x96_offset(source, band) + position;
                let to = x96_offset(channel, band) + position;
                for index in 0..samples {
                    let value = i64::from(x96.samples[from + index]);
                    x96.samples[to + index] = clip(round_shift(value * scale, 17));
                }
            }
        }
        Ok(position + samples)
    }
}
