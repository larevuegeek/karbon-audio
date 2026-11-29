//! Décodage des canaux d'une trame Core (ETSI TS 102 114, 5.4.3 à 5.6) : en-tête de codage,
//! puis pour chaque sous-trame informations annexes, sous-bandes hautes en VQ, LFE et
//! sous-sous-trames ; ADPCM inverse et intensité conjointe donnent les échantillons de
//! sous-bande, que la synthèse QMF et l'interpolation du LFE transforment en PCM.
//! Le canal XCh (6.4) suit la même syntaxe, sans nombre de sous-trames, SSC ni LFE.
//! Aucune allocation par trame.

use super::dts_crc::CrcCheck;
use super::dts_header::{BLOCKS_PER_SUBSUBFRAME, CoreHeader};
use super::dts_huffman::{HUFFMAN_BOOKS, HuffmanBooks};
use super::dts_qmf::{LFE_HISTORY, QmfSynthesis, Quad, interpolate_lfe};
use super::dts_qmf_fixed::{FixedSynthesis, interpolate_lfe_fixed, upsample_lfe_x96_fixed};
use super::dts_qmf_fixed_tables::JOINT_SCALE_Q17;
use super::dts_qmf64::Qmf64Synthesis;
use super::dts_tables::{LOSSLESS_STEP, LOSSY_STEP, SCALE_FACTOR_6BIT, SCALE_FACTOR_7BIT};
use super::dts_vq_tables::{ADPCM_VQ, HIGH_FREQUENCY_VQ};
use super::dts_x96::X96State;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

/// Canaux codés au plus : cinq principaux, plus ceux des extensions.
pub(super) const MAX_CHANNELS: usize = 8;
pub(super) const SUBBANDS: usize = 32;
pub(super) const ADPCM_ORDER: usize = 4;
pub(super) const MAX_BLOCKS: usize = 128;
pub(super) const BAND_LEN: usize = ADPCM_ORDER + MAX_BLOCKS;
const MAX_ABITS: u32 = 26;
pub(super) const MAX_SUBFRAMES: usize = 16;
/// Échantillons décimés du LFE par trame au plus (128 blocs, interpolation × 64).
const MAX_LFE: usize = MAX_BLOCKS / 2;
/// Domaine des sous-bandes en entiers de 24 bits, comme le décodeur de référence en virgule
/// fixe : pas Q22 et facteurs d'échelle entiers (annexe D), coefficients ADPCM Q13,
/// intensité conjointe Q17, arrondi au plus proche. Les échantillons et la prédiction sont
/// bornés à 24 bits signés : un signal proche de la pleine échelle peut atteindre cette borne.
#[inline(always)]
pub(super) fn clip(value: i64) -> i32 {
    value.clamp(-(1 << 23), (1 << 23) - 1) as i32
}

/// `value / 2^bits` arrondi au plus proche (demi vers +∞).
#[inline(always)]
pub(super) fn round_shift(value: i64, bits: u32) -> i64 {
    if bits == 0 {
        value
    } else {
        (value + (1 << (bits - 1))) >> bits
    }
}

/// Pas Q22 × facteur d'échelle ramené à 24 bits significatifs, et décalage d'arrondi de
/// l'échantillon quantifié : `round_shift(index · facteur, décalage)`.
#[inline(always)]
pub(super) fn dequantizer(step: u32, scale: i32) -> (i64, u32) {
    let mut factor = i64::from(step) * i64::from(scale);
    let mut shift = 0;
    if factor > 1 << 23 {
        shift = (factor >> 23).ilog2() + 1;
        factor >>= shift;
    }
    (factor, 22u32.saturating_sub(shift))
}

/// Bits de SEL par ABITS 1 à 10, et nombre de ses valeurs désignant un code de Huffman.
const SELECT_BITS: [u32; 10] = [1, 2, 2, 2, 2, 3, 3, 3, 3, 3];
const HUFFMAN_SELECTS: [u8; 10] = [1, 3, 3, 3, 3, 7, 7, 7, 7, 7];
/// Tableau 5-27 : ajustement du facteur d'échelle des codes de Huffman, Q22.
const ADJUSTMENT: [i64; 4] = [4_194_304, 4_718_592, 5_242_880, 6_029_312];
const NO_ADJUSTMENT: i64 = 1 << 22;
/// Bits des codes en blocs de quatre échantillons (3, 5, 7, 9, 13, 17 ou 25 niveaux), par
/// ABITS 1 à 7.
pub(super) const BLOCK_BITS: [u32; 7] = [7, 10, 12, 13, 15, 17, 19];
/// Pas de quantification du LFE (0,035), Q27.
const LFE_STEP: i64 = 4_697_620;

/// Paramètres de codage d'un canal, valables pour toute la trame.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ChannelCoding {
    /// nSUBS : sous-bandes actives.
    pub subbands: usize,
    /// nVQSUB : première sous-bande codée en VQ.
    pub vq_start: usize,
    /// JOINX : canal source + 1, ou 0.
    pub joint: usize,
    pub transition_book: usize,
    pub scale_book: usize,
    pub allocation_book: usize,
    pub select: [u8; 10],
    pub adjustment: [i64; 10],
}

/// Informations annexes d'un canal pour la sous-trame courante.
#[derive(Debug, Clone, Copy)]
pub(super) struct ChannelSide {
    pub prediction: [bool; SUBBANDS],
    pub predictor: [u16; SUBBANDS],
    pub abits: [u8; SUBBANDS],
    pub transition: [u8; SUBBANDS],
    pub scales: [[i32; 2]; SUBBANDS],
    /// Q17.
    pub joint_scales: [i32; SUBBANDS],
}

impl Default for ChannelSide {
    fn default() -> Self {
        Self {
            prediction: [false; SUBBANDS],
            predictor: [0; SUBBANDS],
            abits: [0; SUBBANDS],
            transition: [0; SUBBANDS],
            scales: [[0; 2]; SUBBANDS],
            joint_scales: [0; SUBBANDS],
        }
    }
}

pub(super) struct CoreDecoder {
    /// Canaux décodés dans la trame courante.
    channels: usize,
    pub(super) coding: [ChannelCoding; MAX_CHANNELS],
    pub(super) side: [ChannelSide; MAX_CHANNELS],
    pub(super) subframes: usize,
    /// Sous-sous-trames de chaque sous-trame (lues par le Core, reprises par XCh).
    pub(super) subsubframes: [usize; MAX_SUBFRAMES],
    /// Échantillons de sous-bande : `[canal][bande][historique ADPCM + blocs]`.
    pub(super) subbands: Vec<i32>,
    /// Échantillons décimés du LFE, précédés de l'historique.
    lfe: [f32; LFE_HISTORY + MAX_LFE],
    lfe_count: usize,
    qmf: Vec<QmfSynthesis>,
    /// Bancs entiers (sortie bit à bit sous l'XLL) et dernier échantillon LFE à 48 kHz (X96).
    fixed: Vec<FixedSynthesis>,
    /// Bancs flottants à 64 bandes (X96 avec perte).
    qmf64: Vec<Qmf64Synthesis>,
    lfe_x96_history: i32,
    lfe_x96_history_float: f32,
    /// Bandes transmises au banc de synthèse : actives, étendues par le résidu XBR.
    pub(super) synth_bands: [usize; MAX_CHANNELS],
    /// Sous-sous-trame de transition de chaque sous-trame, reprise par l'XBR.
    pub(super) transitions: Box<[[[u8; SUBBANDS]; MAX_CHANNELS]; MAX_SUBFRAMES]>,
    /// Sous-bandes de l'extension X96.
    pub(super) x96: X96State,
    /// Contrôles des en-têtes XBR, X96 et XXCh.
    pub(super) crc: CrcCheck,
}

pub(super) fn band_offset(channel: usize, band: usize) -> usize {
    (channel * SUBBANDS + band) * BAND_LEN + ADPCM_ORDER
}

/// Facteur d'échelle de l'intensité conjointe, en Q17 (arrondi du décodeur de référence).
pub(super) fn joint_scale(index: usize) -> i32 {
    JOINT_SCALE_Q17[index]
}

/// Table de facteurs d'échelle de SHUFF ; les index réservés (au-delà de la table de la
/// norme, dans les 64 ou 128 codes possibles) valent un facteur nul.
pub(super) fn scale_factor(book: usize, index: i32) -> io::Result<i32> {
    let (table, size): (&[u32], i32) = if book == 6 {
        (&SCALE_FACTOR_7BIT, 128)
    } else {
        (&SCALE_FACTOR_6BIT, 64)
    };
    if !(0..size).contains(&index) {
        return Err(invalid_data("Index de facteur d'échelle DTS invalide"));
    }
    Ok(table.get(index as usize).map_or(0, |&value| value as i32))
}

impl CoreDecoder {
    pub(super) fn new() -> Self {
        Self {
            channels: 0,
            coding: [ChannelCoding::default(); MAX_CHANNELS],
            side: [ChannelSide::default(); MAX_CHANNELS],
            subframes: 0,
            subsubframes: [0; MAX_SUBFRAMES],
            subbands: vec![0; MAX_CHANNELS * SUBBANDS * BAND_LEN],
            lfe: [0.0; LFE_HISTORY + MAX_LFE],
            lfe_count: 0,
            qmf: (0..MAX_CHANNELS).map(|_| QmfSynthesis::new()).collect(),
            fixed: (0..MAX_CHANNELS).map(|_| FixedSynthesis::new()).collect(),
            qmf64: (0..MAX_CHANNELS).map(|_| Qmf64Synthesis::new()).collect(),
            lfe_x96_history: 0,
            lfe_x96_history_float: 0.0,
            synth_bands: [0; MAX_CHANNELS],
            transitions: Box::new([[[0; SUBBANDS]; MAX_CHANNELS]; MAX_SUBFRAMES]),
            x96: X96State::new(),
            crc: CrcCheck::default(),
        }
    }

    /// Oublie tout historique (déplacement dans le flux).
    pub(super) fn reset(&mut self) {
        self.subbands.fill(0);
        self.lfe.fill(0.0);
        for qmf in &mut self.qmf {
            qmf.reset();
        }
        self.reset_fixed();
        for qmf in &mut self.qmf64 {
            qmf.reset();
        }
        self.x96.reset();
    }

    /// Efface l'état des bancs entiers (changement de banc ou déplacement).
    pub(super) fn reset_fixed(&mut self) {
        for fixed in &mut self.fixed {
            fixed.reset();
        }
        self.lfe_x96_history = 0;
        self.lfe_x96_history_float = 0.0;
    }

    /// Nouveau départ du flux : en plus de `reset`, le générateur de bruit X96 repart.
    pub(super) fn restart(&mut self) {
        self.reset();
        self.x96.restart();
    }

    /// Synthèse flottante à 64 bandes (X96 avec perte) des canaux décodés : sous-bandes du
    /// Core et du X96 additionnées ; le canal `index` va dans `planes[map[index]]`.
    pub(super) fn synthesize_x96(
        &mut self,
        header: &CoreHeader,
        planes: &mut [Vec<f32>],
        map: &[usize],
    ) {
        let blocks = header.blocks;
        for (channel, &plane) in map.iter().enumerate().take(self.channels) {
            let active = self.synth_bands[channel];
            let base = band_offset(channel, 0);
            let high = channel < self.x96.channels;
            let qmf = &mut self.qmf64[channel];
            let mut input = [Quad::default(); 64];
            // Quatre instants à la fois : `blocks` est un multiple de 8.
            let (chunks, _) = planes[plane][..blocks * 64].as_chunks_mut::<64>();
            for (group, outputs) in chunks.chunks_exact_mut(4).enumerate() {
                let block = group * 4;
                for (band, value) in input.iter_mut().enumerate() {
                    // Bande sans Core : X96 seul (somme avec zéro).
                    let mut samples = [0i32; 4];
                    if band < active {
                        let start = base + band * BAND_LEN + block;
                        samples.copy_from_slice(&self.subbands[start..start + 4]);
                    }
                    if high {
                        let x96 = &self.x96.band(channel, band)[block..block + 4];
                        for (sample, &high) in samples.iter_mut().zip(x96) {
                            *sample = sample.wrapping_add(high);
                        }
                    }
                    *value = Quad(samples.map(|sample| sample as f32));
                }
                qmf.synthesize4(&input, outputs);
            }
        }
    }

    /// LFE flottant suréchantillonné × 2 (sortie X96 avec perte) : interpolation × 64 puis
    /// interpolation linéaire au quart et aux trois quarts, comme la sortie flottante du
    /// décodeur de référence.
    pub(super) fn synthesize_lfe_x96(&mut self, header: &CoreHeader, plane: &mut [f32]) {
        if header.lfe == 0 {
            return;
        }
        let factor = if header.lfe == 1 { 128 } else { 64 };
        let count = self.lfe_count;
        let samples = count * factor;
        interpolate_lfe(
            &self.lfe[..LFE_HISTORY + count],
            factor,
            &mut plane[samples..2 * samples],
        );
        let mut previous = self.lfe_x96_history_float;
        for index in 0..samples {
            let current = plane[samples + index];
            plane[2 * index] = 0.25 * current + 0.75 * previous;
            plane[2 * index + 1] = 0.75 * current + 0.25 * previous;
            previous = current;
        }
        self.lfe_x96_history_float = previous;
        self.lfe.copy_within(count..count + LFE_HISTORY, 0);
    }

    /// Canaux décodés par la dernière trame.
    pub(super) fn channels(&self) -> usize {
        self.channels
    }

    /// Décode les canaux principaux du Core ; le lecteur est placé après l'en-tête de flux.
    pub(super) fn decode_core(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
    ) -> io::Result<()> {
        let subframes = reader.read_bits(4)? as usize + 1;
        let channels = reader.read_bits(3)? as usize + 1;
        if channels != header.primary_channels() {
            return Err(invalid_data("Nombre de canaux DTS incohérent"));
        }
        self.channels = 0;
        self.subframes = subframes;
        self.lfe_count = 0;
        self.decode_channels(reader, header, 0, channels, true, None)
    }

    /// Décode le canal XCh, placé en `channels()` ; le lecteur est placé après PCHS.
    pub(super) fn decode_xch(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
    ) -> io::Result<()> {
        let first = self.channels;
        self.decode_channels(reader, header, first, 1, false, None)
    }

    /// Décode `count` canaux d'un ensemble XXCh placés en `channels()` ; le lecteur est
    /// placé après les champs propres à l'XXCh de l'en-tête d'ensemble, qui finit au bit
    /// `header_end`.
    pub(super) fn decode_xxch_channels(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        count: usize,
        header_end: usize,
    ) -> io::Result<()> {
        let first = self.channels;
        self.decode_channels(reader, header, first, count, false, Some(header_end))
    }

    /// Revient aux canaux du Core (extension de canaux illisible).
    pub(super) fn truncate_channels(&mut self, channels: usize) {
        self.channels = self.channels.min(channels);
    }

    fn decode_channels(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        first: usize,
        count: usize,
        core: bool,
        xxch_header_end: Option<usize>,
    ) -> io::Result<()> {
        let end = first + count;
        if end > MAX_CHANNELS {
            return Err(invalid_data("Trop de canaux DTS"));
        }
        self.read_coding_header(reader, header, first, end, xxch_header_end)?;
        if !header.predictor_history {
            for channel in first..end {
                for band in 0..SUBBANDS {
                    let offset = band_offset(channel, band);
                    self.subbands[offset - ADPCM_ORDER..offset].fill(0);
                }
            }
        }
        let books = &*HUFFMAN_BOOKS;
        let mut position = 0;
        for subframe in 0..self.subframes {
            if core {
                self.subsubframes[subframe] = reader.read_bits(2)? as usize + 1;
                // PSC : sous-sous-trame partielle, seulement en trame de terminaison.
                reader.read_bits(3)?;
            }
            let subsubframes = self.subsubframes[subframe];
            self.read_side_information(reader, header, books, first, end, subsubframes)?;
            for channel in first..end {
                self.transitions[subframe][channel] = self.side[channel].transition;
            }
            position = self.read_audio(
                reader,
                header,
                books,
                first,
                end,
                core,
                subsubframes,
                position,
            )?;
        }
        if position != header.blocks {
            return Err(invalid_data("Sous-trames DTS incomplètes"));
        }
        self.channels = end;
        self.finish_channels(header, first, end);
        Ok(())
    }

    fn read_coding_header(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        first: usize,
        end: usize,
        xxch_header_end: Option<usize>,
    ) -> io::Result<()> {
        for channel in first..end {
            let subbands = reader.read_bits(5)? as usize + 2;
            if subbands > SUBBANDS {
                return Err(invalid_data("Sous-bandes DTS actives invalides"));
            }
            self.coding[channel].subbands = subbands;
        }
        for channel in first..end {
            self.coding[channel].vq_start = reader.read_bits(5)? as usize + 1;
        }
        for channel in first..end {
            let mut joint = reader.read_bits(3)? as usize;
            // XXCh : index relatif au début de l'ensemble.
            if joint > 0 && xxch_header_end.is_some() {
                joint += first - 1;
            }
            // La source doit être un canal déjà présent dans la trame.
            if joint > end {
                return Err(invalid_data("Intensité conjointe DTS invalide"));
            }
            self.coding[channel].joint = joint;
        }
        for channel in first..end {
            self.coding[channel].transition_book = reader.read_bits(2)? as usize;
        }
        for channel in first..end {
            let book = reader.read_bits(3)? as usize;
            if book == 7 {
                return Err(invalid_data("Code des facteurs d'échelle DTS invalide"));
            }
            self.coding[channel].scale_book = book;
        }
        for channel in first..end {
            let book = reader.read_bits(3)? as usize;
            if book == 7 {
                return Err(invalid_data("Code d'allocation DTS invalide"));
            }
            self.coding[channel].allocation_book = book;
        }
        for (index, &bits) in SELECT_BITS.iter().enumerate() {
            for channel in first..end {
                self.coding[channel].select[index] = reader.read_bits(bits)? as u8;
            }
        }
        for (index, &huffman) in HUFFMAN_SELECTS.iter().enumerate() {
            for channel in first..end {
                self.coding[channel].adjustment[index] =
                    if self.coding[channel].select[index] < huffman {
                        ADJUSTMENT[reader.read_bits(2)? as usize]
                    } else {
                        NO_ADJUSTMENT
                    };
            }
        }
        match xxch_header_end {
            Some(end) => {
                let position = reader.position();
                if position > end {
                    return Err(invalid_data("En-tête d'ensemble XXCh tronqué"));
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

    fn read_side_information(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        books: &HuffmanBooks,
        first: usize,
        end: usize,
        subsubframes: usize,
    ) -> io::Result<()> {
        for channel in first..end {
            let subbands = self.coding[channel].subbands;
            let side = &mut self.side[channel];
            for band in 0..subbands {
                side.prediction[band] = reader.read_bit()?;
            }
        }
        for channel in first..end {
            let subbands = self.coding[channel].subbands;
            let side = &mut self.side[channel];
            for band in 0..subbands {
                if side.prediction[band] {
                    side.predictor[band] = reader.read_bits(12)? as u16;
                }
            }
        }
        for channel in first..end {
            let coding = self.coding[channel];
            let side = &mut self.side[channel];
            for band in 0..coding.vq_start {
                let abits = if coding.allocation_book < 5 {
                    books.bit_allocation[coding.allocation_book].decode(reader)? as u32
                } else {
                    reader.read_bits(coding.allocation_book as u32 - 1)?
                };
                if abits > MAX_ABITS {
                    return Err(invalid_data("Allocation de bits DTS invalide"));
                }
                side.abits[band] = abits as u8;
            }
        }
        for channel in first..end {
            let coding = self.coding[channel];
            let side = &mut self.side[channel];
            side.transition = [0; SUBBANDS];
            // Une transition suppose plusieurs sous-sous-trames.
            if subsubframes > 1 {
                let book = &books.transition_mode[coding.transition_book];
                for band in 0..coding.vq_start {
                    if side.abits[band] > 0 {
                        side.transition[band] = book.decode(reader)? as u8;
                    }
                }
            }
        }
        for channel in first..end {
            let coding = self.coding[channel];
            let side = &mut self.side[channel];
            let book = coding.scale_book;
            let mut index = 0i32;
            let mut next_scale = |reader: &mut BitReader| -> io::Result<i32> {
                if book < 5 {
                    // Codes de Huffman : différences des index successifs.
                    index += books.scale_factor[book].decode(reader)?;
                } else {
                    index = reader.read_bits(book as u32 + 1)? as i32;
                }
                scale_factor(book, index)
            };
            for band in 0..coding.vq_start {
                if side.abits[band] > 0 {
                    side.scales[band][0] = next_scale(reader)?;
                    if side.transition[band] > 0 {
                        side.scales[band][1] = next_scale(reader)?;
                    }
                } else {
                    side.scales[band][0] = 0;
                }
            }
            for band in coding.vq_start..coding.subbands {
                side.scales[band][0] = next_scale(reader)?;
            }
        }
        let mut joint_books = [0usize; MAX_CHANNELS];
        for channel in first..end {
            if self.coding[channel].joint > 0 {
                let book = reader.read_bits(3)? as usize;
                if book == 7 {
                    return Err(invalid_data("Code d'intensité conjointe DTS invalide"));
                }
                joint_books[channel] = book;
            }
        }
        for channel in first..end {
            let joint = self.coding[channel].joint;
            if joint == 0 {
                continue;
            }
            let book = joint_books[channel];
            let from = self.coding[channel].subbands;
            let to = self.coding[joint - 1].subbands;
            for band in from..to {
                let code = if book < 5 {
                    books.scale_factor[book].decode(reader)?
                } else {
                    reader.read_bits(book as u32 + 1)? as i32
                };
                let index = code + 64;
                if !(0..JOINT_SCALE_Q17.len() as i32).contains(&index) {
                    return Err(invalid_data("Facteur d'intensité conjointe DTS invalide"));
                }
                self.side[channel].joint_scales[band] = joint_scale(index as usize);
            }
        }
        // Coefficient de dynamique : non appliqué, comme le décodeur de référence par défaut.
        if header.dynamic_range && first == 0 {
            reader.read_bits(8)?;
        }
        if header.crc_present {
            reader.read_bits(16)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_audio(
        &mut self,
        reader: &mut BitReader,
        header: &CoreHeader,
        books: &HuffmanBooks,
        first: usize,
        end: usize,
        core: bool,
        subsubframes: usize,
        position: usize,
    ) -> io::Result<usize> {
        let samples = subsubframes * BLOCKS_PER_SUBSUBFRAME;
        if position + samples > header.blocks {
            return Err(invalid_data("Sous-trames DTS trop longues"));
        }
        // Sous-bandes hautes en VQ : un vecteur de 32 échantillons par bande.
        for channel in first..end {
            let coding = self.coding[channel];
            for band in coding.vq_start..coding.subbands {
                let vector = &HIGH_FREQUENCY_VQ[reader.read_bits(10)? as usize];
                // Éléments × 2^4 : arrondis après division.
                let scale = i64::from(self.side[channel].scales[band][0]);
                let offset = band_offset(channel, band) + position;
                for (sample, &value) in self.subbands[offset..offset + samples]
                    .iter_mut()
                    .zip(vector)
                {
                    *sample = clip((i64::from(value) * scale + 8) >> 4);
                }
            }
        }
        if core && header.lfe > 0 {
            let count = 2 * usize::from(header.lfe) * subsubframes;
            let start = LFE_HISTORY + self.lfe_count;
            if self.lfe_count + count > MAX_LFE {
                return Err(invalid_data("Échantillons LFE DTS en trop"));
            }
            let mut quantized = [0i64; MAX_LFE];
            for value in &mut quantized[..count] {
                *value = i64::from(reader.read_signed(8)?);
            }
            // Index réservés de la table 7 bits : facteur nul.
            let index = reader.read_bits(8)? as i32;
            if index >= 128 {
                return Err(invalid_data("Facteur d'échelle LFE DTS invalide"));
            }
            // Facteur × 0,035 en Q4, puis échantillons entiers de 24 bits.
            let scale = round_shift(i64::from(scale_factor(6, index)?) * LFE_STEP, 23);
            for (sample, &value) in self.lfe[start..start + count].iter_mut().zip(&quantized) {
                *sample = clip((value * scale) >> 4) as f32;
            }
            self.lfe_count += count;
        }
        let steps: &[u32; 27] = if header.lossless {
            &LOSSLESS_STEP
        } else {
            &LOSSY_STEP
        };
        for subsubframe in 0..subsubframes {
            let offset_in_band = position + subsubframe * BLOCKS_PER_SUBSUBFRAME;
            for channel in first..end {
                let coding = self.coding[channel];
                for band in 0..coding.vq_start {
                    let side = &self.side[channel];
                    let abits = usize::from(side.abits[band]);
                    let mut values = [0i32; BLOCKS_PER_SUBSUBFRAME];
                    let huffman = extract_audio(reader, books, &coding, abits, &mut values)?;
                    let transition = usize::from(side.transition[band]);
                    let mut scale = i64::from(if transition == 0 || subsubframe < transition {
                        side.scales[band][0]
                    } else {
                        side.scales[band][1]
                    });
                    if huffman {
                        scale = i64::from(clip((coding.adjustment[abits - 1] * scale) >> 22));
                    }
                    // Pas Q22 × facteur, ramené à 24 bits significatifs avant le produit.
                    let (factor, bits) = dequantizer(steps[abits], scale as i32);
                    let offset = band_offset(channel, band) + offset_in_band;
                    for (sample, &value) in self.subbands[offset..offset + BLOCKS_PER_SUBSUBFRAME]
                        .iter_mut()
                        .zip(&values)
                    {
                        *sample = clip(round_shift(i64::from(value) * factor, bits));
                    }
                }
            }
            if (subsubframe == subsubframes - 1 || header.dsync_per_subsubframe)
                && reader.read_bits(16)? != 0xFFFF
            {
                return Err(invalid_data("Mot DSYNC DTS invalide"));
            }
        }
        // ADPCM inverse, sur toutes les bandes actives.
        for channel in first..end {
            let coding = self.coding[channel];
            let side = &self.side[channel];
            for band in 0..coding.subbands {
                if !side.prediction[band] {
                    continue;
                }
                let coefficients = ADPCM_VQ[usize::from(side.predictor[band])].map(i64::from);
                let offset = band_offset(channel, band) + position;
                let band_samples = &mut self.subbands[offset - ADPCM_ORDER..offset + samples];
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
        // Intensité conjointe : copie mise à l'échelle des bandes du canal source.
        for channel in first..end {
            let joint = self.coding[channel].joint;
            if joint == 0 {
                continue;
            }
            let source = joint - 1;
            for band in self.coding[channel].subbands..self.coding[source].subbands {
                let scale = i64::from(self.side[channel].joint_scales[band]);
                let from = band_offset(source, band) + position;
                let to = band_offset(channel, band) + position;
                for index in 0..samples {
                    let value = i64::from(self.subbands[from + index]);
                    self.subbands[to + index] = clip(round_shift(value * scale, 17));
                }
            }
        }
        Ok(position + samples)
    }

    /// Fin de trame : les bandes inactives (historique compris) sont effacées ; les quatre
    /// derniers échantillons des autres deviennent l'historique ADPCM de la trame suivante,
    /// avant tout résidu XBR (qui ne participe pas à la prédiction).
    fn finish_channels(&mut self, header: &CoreHeader, first: usize, end: usize) {
        let blocks = header.blocks;
        for channel in first..end {
            let active = self.active_subbands(channel);
            self.synth_bands[channel] = active;
            for band in 0..active {
                let offset = band_offset(channel, band);
                self.subbands.copy_within(
                    offset + blocks - ADPCM_ORDER..offset + blocks,
                    offset - ADPCM_ORDER,
                );
            }
            for band in active..SUBBANDS {
                let offset = band_offset(channel, band);
                self.subbands[offset - ADPCM_ORDER..offset + blocks].fill(0);
            }
        }
    }

    /// Bandes non nulles d'un canal : actives, ou copiées par l'intensité conjointe.
    pub(super) fn active_subbands(&self, channel: usize) -> usize {
        let coding = self.coding[channel];
        let mut active = coding.subbands;
        if coding.joint > 0 {
            active = active.max(self.coding[coding.joint - 1].subbands);
        }
        active
    }

    /// Synthèse PCM des canaux décodés : le canal `index` va dans `planes[map[index]]`
    /// (`header.samples()` échantillons), le LFE dans `planes[lfe]`.
    pub(super) fn synthesize(
        &mut self,
        header: &CoreHeader,
        planes: &mut [Vec<f32>],
        map: &[usize],
        lfe: Option<usize>,
    ) {
        let blocks = header.blocks;
        for (channel, &plane) in map.iter().enumerate().take(self.channels) {
            let qmf = &mut self.qmf[channel];
            qmf.set_filter(header.perfect_filter);
            let active = self.synth_bands[channel];
            let base = band_offset(channel, 0);
            let mut input = [Quad::default(); SUBBANDS];
            // Quatre instants à la fois : `blocks` est un multiple de 8.
            let (chunks, _) = planes[plane][..blocks * 32].as_chunks_mut::<32>();
            for (group, outputs) in chunks.chunks_exact_mut(4).enumerate() {
                for (band, value) in input[..active].iter_mut().enumerate() {
                    let start = base + band * BAND_LEN + group * 4;
                    let samples = &self.subbands[start..start + 4];
                    *value = Quad(std::array::from_fn(|lane| samples[lane] as f32));
                }
                qmf.synthesize4(&input, outputs);
            }
        }
        if let (true, Some(plane)) = (header.lfe > 0, lfe) {
            let factor = if header.lfe == 1 { 128 } else { 64 };
            let count = self.lfe_count;
            interpolate_lfe(
                &self.lfe[..LFE_HISTORY + count],
                factor,
                &mut planes[plane][..count * factor],
            );
            self.lfe.copy_within(count..count + LFE_HISTORY, 0);
        }
    }

    /// Synthèse entière (24 bits) des canaux décodés, comme `synthesize`. Avec `x96`, banc à
    /// 64 bandes au double de la fréquence, le LFE étant suréchantillonné : les sous-bandes
    /// X96 décodées s'ajoutent à celles du Core si `x96_data`, sinon les bandes hautes sont
    /// nulles (le résidu XLL remplace alors le X96). Refus du LFE interpolé × 128.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn synthesize_fixed(
        &mut self,
        header: &CoreHeader,
        planes: &mut [Vec<i32>],
        map: &[usize],
        lfe: Option<usize>,
        x96: bool,
        x96_data: bool,
    ) -> io::Result<()> {
        if header.lfe == 1 && lfe.is_some() {
            return Err(unsupported("LFE DTS interpolé × 128 en virgule fixe"));
        }
        let blocks = header.blocks;
        for (channel, &plane) in map.iter().enumerate().take(self.channels) {
            let active = self.synth_bands[channel];
            let base = band_offset(channel, 0);
            let fixed = &mut self.fixed[channel];
            if x96 {
                let high = x96_data && channel < self.x96.channels;
                let mut input = [0i32; 64];
                for (block, output) in planes[plane][..blocks * 64]
                    .chunks_exact_mut(64)
                    .enumerate()
                {
                    for (band, value) in input[..active].iter_mut().enumerate() {
                        *value = self.subbands[base + band * BAND_LEN + block];
                    }
                    if high {
                        for (band, value) in input.iter_mut().enumerate() {
                            let sample = self.x96.sample(channel, band, block);
                            *value = if band < active {
                                value.wrapping_add(sample)
                            } else {
                                sample
                            };
                        }
                    }
                    fixed.synthesize64(&input, output);
                }
            } else {
                let mut input = [0i32; 32];
                for (block, output) in planes[plane][..blocks * 32]
                    .chunks_exact_mut(32)
                    .enumerate()
                {
                    for (band, value) in input[..active].iter_mut().enumerate() {
                        *value = self.subbands[base + band * BAND_LEN + block];
                    }
                    fixed.synthesize32(header.perfect_filter, &input, output);
                }
            }
        }
        if let (true, Some(plane)) = (header.lfe > 0, lfe) {
            let count = self.lfe_count;
            let mut decimated = [0i32; LFE_HISTORY + MAX_LFE];
            for (value, &sample) in decimated.iter_mut().zip(&self.lfe[..LFE_HISTORY + count]) {
                *value = sample as i32;
            }
            let samples = count * 64;
            let output = &mut planes[plane];
            if x96 {
                interpolate_lfe_fixed(
                    &decimated[..LFE_HISTORY + count],
                    &mut output[samples..2 * samples],
                );
                upsample_lfe_x96_fixed(&mut output[..2 * samples], &mut self.lfe_x96_history);
            } else {
                interpolate_lfe_fixed(&decimated[..LFE_HISTORY + count], &mut output[..samples]);
            }
            self.lfe.copy_within(count..count + LFE_HISTORY, 0);
        }
        Ok(())
    }
}

/// Code en bloc (C.3.2) : quatre index en base `LEVELS`, le premier en poids faible, centrés.
/// Faux si le code dépasse LEVELS^4.
#[inline(always)]
pub(super) fn split_block<const LEVELS: u32>(mut code: u32, values: &mut [i32]) -> bool {
    let offset = (LEVELS as i32 - 1) / 2;
    for value in values.iter_mut() {
        *value = (code % LEVELS) as i32 - offset;
        code /= LEVELS;
    }
    code == 0
}

/// Lit les 8 index de quantification d'une sous-bande dans une sous-sous-trame. Renvoie vrai
/// s'ils sont codés en Huffman (le facteur d'échelle est alors ajusté).
pub(super) fn extract_audio(
    reader: &mut BitReader,
    books: &HuffmanBooks,
    coding: &ChannelCoding,
    abits: usize,
    values: &mut [i32; BLOCKS_PER_SUBSUBFRAME],
) -> io::Result<bool> {
    if abits == 0 {
        values.fill(0);
        return Ok(false);
    }
    if abits <= 10 {
        let select = coding.select[abits - 1];
        if select < HUFFMAN_SELECTS[abits - 1] {
            let book = &books.quant_index[abits - 1][usize::from(select)];
            for value in values.iter_mut() {
                *value = book.decode(reader)?;
            }
            return Ok(true);
        }
        if abits <= 7 {
            let bits = BLOCK_BITS[abits - 1];
            for half in values.chunks_exact_mut(4) {
                let code = reader.read_bits(bits)?;
                // Divisions par des constantes : le compilateur les remplace par des produits.
                let valid = match abits {
                    1 => split_block::<3>(code, half),
                    2 => split_block::<5>(code, half),
                    3 => split_block::<7>(code, half),
                    4 => split_block::<9>(code, half),
                    5 => split_block::<13>(code, half),
                    6 => split_block::<17>(code, half),
                    _ => split_block::<25>(code, half),
                };
                if !valid {
                    return Err(invalid_data("Code en bloc DTS invalide"));
                }
            }
            return Ok(false);
        }
    }
    // Sans codage supplémentaire : entiers signés de ABITS − 3 bits.
    let bits = abits as u32 - 3;
    for value in values.iter_mut() {
        *value = reader.read_signed(bits)?;
    }
    Ok(false)
}

#[cfg(test)]
#[path = "dts_core_tests.rs"]
mod tests;
