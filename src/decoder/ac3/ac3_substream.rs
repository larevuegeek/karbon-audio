//! Décodage d'un sous-flux AC-3 ou E-AC-3 : trame audio (annexe E § E.1.2.3), blocs audio
//! (§ 4.3.3 et E.1.2.4), puis reconstruction : exposants, allocation de bits, mantisses,
//! découplage, rematriçage, compression dynamique facultative, extension spectrale et
//! transformée inverse. L'état reste en place d'une trame à l'autre : aucune allocation.
//!
//! Non pris en charge : couplage amélioré (ECPL, trame rejetée comme par FFmpeg) ; le
//! traitement du pré-bruit des transitoires est lu mais pas appliqué (comme FFmpeg).

use super::ac3_bit_allocation::{AllocationParams, BitAllocator, ChannelAllocation, DeltaAllocation};
use super::ac3_dither::Ac3Random;
use super::ac3_header::{ACMOD_CHANNELS, Ac3Header, read_bsi};
use super::ac3_imdct::Ac3Imdct;
use super::ac3_mantissas::{MantissaGroups, read_mantissas};
use super::ac3_tables::{BAP_TAB, FAST_GAIN, POW2_NEG, REMATRIX_BANDS};
use super::eac3_aht::{HEBAP_TAB, read_aht_mantissas};
use super::eac3_spx::{SpxBands, SpxChannel, apply_spectral_extension, blend_factors};
use super::ac3_bit_reader::Ac3BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(super) const LFE: usize = 5;
pub(super) const CPL: usize = 6;
const REUSE: u8 = 0;

/// Tableau E.1.9 : stratégies d'exposants de la trame (0 = réutilisation, 1 à 3 = D15 à D45).
const FRAME_EXP_STRATEGIES: [[u8; 6]; 32] = [
    [1, 0, 0, 0, 0, 0], [1, 0, 0, 0, 0, 3], [1, 0, 0, 0, 2, 0], [1, 0, 0, 0, 3, 3],
    [2, 0, 0, 2, 0, 0], [2, 0, 0, 2, 0, 3], [2, 0, 0, 3, 2, 0], [2, 0, 0, 3, 3, 3],
    [2, 0, 1, 0, 0, 0], [2, 0, 2, 0, 0, 3], [2, 0, 2, 0, 2, 0], [2, 0, 2, 0, 3, 3],
    [2, 0, 3, 2, 0, 0], [2, 0, 3, 2, 0, 3], [2, 0, 3, 3, 2, 0], [2, 0, 3, 3, 3, 3],
    [3, 1, 0, 0, 0, 0], [3, 1, 0, 0, 0, 3], [3, 2, 0, 0, 2, 0], [3, 2, 0, 0, 3, 3],
    [3, 2, 0, 2, 0, 0], [3, 2, 0, 2, 0, 3], [3, 2, 0, 3, 2, 0], [3, 2, 0, 3, 3, 3],
    [3, 3, 1, 0, 0, 0], [3, 3, 2, 0, 0, 3], [3, 3, 2, 0, 2, 0], [3, 3, 2, 0, 3, 3],
    [3, 3, 3, 2, 0, 0], [3, 3, 3, 2, 0, 3], [3, 3, 3, 3, 2, 0], [3, 3, 3, 3, 3, 3],
];

/// Tableaux E.1.10 et E.1.12 : structures de bandes par défaut (indice de sous-bande absolu).
const DEFAULT_SPX_STRUCT: [bool; 17] = [
    false, false, false, false, false, false, false, false, true, false, true, false, true, false,
    true, false, true,
];
const DEFAULT_CPL_STRUCT: [bool; 18] = [
    false, false, false, false, false, false, false, false, true, false, true, true, false, true,
    true, true, true, true,
];

/// État d'un canal codé (pleine bande, LFE ou couplage).
struct Channel {
    exponents: [u8; 256],
    bap: [u8; 256],
    coefficients: [f32; 256],
    /// Mantisses AHT des six blocs, après DCT inverse.
    pre: [[f32; 6]; 256],
    delay: [f32; 256],
    start: usize,
    end: usize,
    strategy: u8,
    snr_offset: i32,
    fast_gain: i32,
    delta: DeltaAllocation,
    block_switch: bool,
    dither: bool,
    coupled: bool,
    first_cpl_coords: bool,
    cpl_coords: [f32; 18],
    spx: bool,
    first_spx_coords: bool,
    spx_factors: SpxChannel,
    aht: bool,
    reallocate: bool,
}

impl Channel {
    fn new() -> Self {
        Self {
            exponents: [0; 256],
            bap: [0; 256],
            coefficients: [0.0; 256],
            pre: [[0.0; 6]; 256],
            delay: [0.0; 256],
            start: 0,
            end: 0,
            strategy: REUSE,
            snr_offset: 0,
            fast_gain: 0,
            delta: DeltaAllocation::default(),
            block_switch: false,
            dither: false,
            coupled: false,
            first_cpl_coords: true,
            cpl_coords: [0.0; 18],
            spx: false,
            first_spx_coords: true,
            spx_factors: SpxChannel::default(),
            aht: false,
            reallocate: true,
        }
    }
}

/// Paramètres de la trame audio E-AC-3 (audfrm).
#[derive(Default)]
struct AudioFrame {
    exp_strategy: [[u8; 7]; 6],
    cpl_strategy: [bool; 6],
    cpl_in_use: [bool; 6],
    snr_strategy: u8,
    block_switch_syntax: bool,
    dither_syntax: bool,
    bit_allocation_syntax: bool,
    fast_gain_syntax: bool,
    delta_syntax: bool,
    skip_syntax: bool,
    frame_csnr: u32,
    frame_fsnr: u32,
    first_cpl_leak: bool,
}

/// Outils partagés par les sous-flux d'un décodeur.
pub(super) struct SharedTools {
    pub random: Ac3Random,
    pub imdct: Ac3Imdct,
    pub allocator: BitAllocator,
    groups: MantissaGroups,
}

impl SharedTools {
    pub(super) fn new() -> Self {
        Self {
            random: Ac3Random::new(),
            imdct: Ac3Imdct::new(),
            allocator: BitAllocator::new(),
            groups: MantissaGroups::default(),
        }
    }
}

pub(super) struct Ac3Substream {
    channels: Vec<Channel>,
    configured: Option<(bool, u8, bool)>,
    eac3: bool,
    stream_type: u8,
    acmod: u8,
    lfe: bool,
    fbw: usize,
    blocks: usize,
    params: AllocationParams,
    /// Compression dynamique : codes dynrng courants et part appliquée (0 = ignorée).
    dynrng: [u8; 2],
    pub drc_scale: f32,
    cpl_in_use: bool,
    cpl_begin: usize,
    cpl_end: usize,
    cpl_struct: [bool; 18],
    cpl_bands: usize,
    cpl_band_sizes: [u8; 18],
    phase_in_use: bool,
    phase: [bool; 18],
    cpl_leak: (i32, i32),
    cpl_aht: bool,
    remat: [bool; 4],
    remat_bands: usize,
    frame: AudioFrame,
    spx_in_use: bool,
    spx_begin_code: u32,
    spx_struct: [bool; 17],
    spx: SpxBands,
    /// Bloc rendu d'un canal codé sans place dans la sortie.
    scratch: [f32; 256],
    /// Compatibilité FFmpeg (banc de comparaison seulement) : voir `ffmpeg_delay_quirk`.
    pub ffmpeg_compat: bool,
    quirk_pending: bool,
}

/// Groupes d'exposants codés différentiellement (§ 6.1.3) ; `previous` : exposant absolu de
/// départ ; écrit `groups × 3 × taille` exposants dans `output`.
fn decode_exponents(
    reader: &mut Ac3BitReader<'_>,
    groups: usize,
    group_size: usize,
    mut previous: i32,
    output: &mut [u8],
) -> io::Result<()> {
    if groups * 3 * group_size > output.len() {
        return Err(invalid_data("Exposants AC-3 hors limites"));
    }
    let mut position = 0;
    for _ in 0..groups {
        let code = reader.bits(7) as i32;
        if code >= 125 {
            return Err(invalid_data("Groupe d'exposants AC-3 invalide"));
        }
        for delta in [code / 25, code % 25 / 5, code % 5] {
            previous += delta - 2;
            if !(0..=24).contains(&previous) {
                return Err(invalid_data("Exposant AC-3 hors plage"));
            }
            output[position..position + group_size].fill(previous as u8);
            position += group_size;
        }
    }
    Ok(())
}

/// Bandes d'une structure : chaque sous-bande à 1 rejoint la bande précédente.
fn band_sizes(structure: &[bool], subbands: usize, sizes: &mut [u8]) -> usize {
    let mut count = 0;
    for (index, &joined) in structure.iter().take(subbands).enumerate() {
        if index > 0 && joined {
            sizes[count - 1] += 12;
        } else {
            sizes[count] = 12;
            count += 1;
        }
    }
    count
}

/// Gain linéaire d'un code dynrng (§ 6.7.2.2) élevé à la part appliquée.
fn dynamic_range_gain(code: u8, scale: f32) -> f32 {
    let shift = i32::from(code as i8 >> 5);
    let gain = f32::from((code & 0x1F) | 0x20) / 64.0 * 2f32.powi(shift + 1);
    gain.powf(scale)
}

impl Ac3Substream {
    pub(super) fn new() -> Self {
        Self {
            channels: (0..7).map(|_| Channel::new()).collect(),
            configured: None,
            eac3: false,
            stream_type: 0,
            acmod: 2,
            lfe: false,
            fbw: 2,
            blocks: 6,
            params: AllocationParams::default(),
            dynrng: [0; 2],
            drc_scale: 0.0,
            cpl_in_use: false,
            cpl_begin: 0,
            cpl_end: 0,
            cpl_struct: [false; 18],
            cpl_bands: 0,
            cpl_band_sizes: [0; 18],
            phase_in_use: false,
            phase: [false; 18],
            cpl_leak: (0, 0),
            cpl_aht: false,
            remat: [false; 4],
            remat_bands: 0,
            frame: AudioFrame::default(),
            spx_in_use: false,
            spx_begin_code: 0,
            spx_struct: [false; 17],
            spx: SpxBands::default(),
            scratch: [0.0; 256],
            ffmpeg_compat: false,
            quirk_pending: true,
        }
    }

    /// Oublie le recouvrement des fenêtres (déplacement, trame perdue).
    pub(super) fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.delay = [0.0; 256];
        }
    }

    fn configure(&mut self, header: &Ac3Header) {
        let key = (header.eac3, header.acmod, header.lfe);
        if self.configured != Some(key) {
            for channel in &mut self.channels {
                *channel = Channel::new();
            }
            self.configured = Some(key);
            self.cpl_in_use = false;
            self.spx_in_use = false;
            self.remat = [false; 4];
        }
        self.eac3 = header.eac3;
        self.stream_type = header.stream_type;
        self.acmod = header.acmod;
        self.lfe = header.lfe;
        self.fbw = ACMOD_CHANNELS[usize::from(header.acmod)];
        self.blocks = header.blocks;
        self.params.rate_code = header.rate_code;
        self.params.rate_shift = if header.eac3 {
            u8::from(header.sample_rate < 32_000)
        } else {
            header.bsid.saturating_sub(8)
        };
        let lfe = &mut self.channels[LFE];
        lfe.start = 0;
        lfe.end = 7;
    }

    /// Décode une trame complète : le canal codé `c` rend `blocks × 256` échantillons dans
    /// `outputs[map[c]]` (ou nulle part si `map[c]` est vide).
    pub(super) fn decode_frame(
        &mut self,
        frame: &[u8],
        header: &Ac3Header,
        tools: &mut SharedTools,
        outputs: &mut [Vec<f32>],
        map: &[Option<usize>; 6],
    ) -> io::Result<()> {
        let data = frame
            .get(..header.frame_len)
            .ok_or_else(|| invalid_data("Trame AC-3 tronquée"))?;
        let mut reader = Ac3BitReader::new(data);
        read_bsi(&mut reader, header)?;
        self.configure(header);
        if self.eac3 {
            self.read_audio_frame(&mut reader, header)?;
        }
        for block in 0..self.blocks {
            self.decode_block(&mut reader, block, tools, outputs, map)?;
        }
        Ok(())
    }

    fn read_audio_frame(&mut self, reader: &mut Ac3BitReader<'_>, header: &Ac3Header) -> io::Result<()> {
        let blocks = self.blocks;
        let fbw = self.fbw;
        let (exp_syntax, aht_syntax) = if blocks == 6 {
            (reader.bit(), reader.bit())
        } else {
            (true, false)
        };
        let frame = &mut self.frame;
        frame.snr_strategy = reader.bits(2) as u8;
        let transient = reader.bit();
        frame.block_switch_syntax = reader.bit();
        frame.dither_syntax = reader.bit();
        frame.bit_allocation_syntax = reader.bit();
        frame.fast_gain_syntax = reader.bit();
        frame.delta_syntax = reader.bit();
        frame.skip_syntax = reader.bit();
        let attenuation_syntax = reader.bit();
        if self.acmod > 1 {
            frame.cpl_strategy[0] = true;
            frame.cpl_in_use[0] = reader.bit();
            for block in 1..blocks {
                frame.cpl_strategy[block] = reader.bit();
                frame.cpl_in_use[block] = if frame.cpl_strategy[block] {
                    reader.bit()
                } else {
                    frame.cpl_in_use[block - 1]
                };
            }
        } else {
            frame.cpl_strategy = [false; 6];
            frame.cpl_in_use = [false; 6];
        }
        if exp_syntax {
            for block in 0..blocks {
                frame.exp_strategy[block][CPL] = if frame.cpl_in_use[block] {
                    reader.bits(2) as u8
                } else {
                    REUSE
                };
                for channel in 0..fbw {
                    frame.exp_strategy[block][channel] = reader.bits(2) as u8;
                }
            }
        } else {
            let coupled_blocks = frame.cpl_in_use[..blocks].iter().filter(|&&used| used).count();
            if self.acmod > 1 && coupled_blocks > 0 {
                let row = FRAME_EXP_STRATEGIES[reader.bits(5) as usize];
                for block in 0..blocks {
                    frame.exp_strategy[block][CPL] = if frame.cpl_in_use[block] { row[block] } else { REUSE };
                }
            } else {
                for block in 0..blocks {
                    frame.exp_strategy[block][CPL] = REUSE;
                }
            }
            for channel in 0..fbw {
                let row = FRAME_EXP_STRATEGIES[reader.bits(5) as usize];
                for block in 0..blocks {
                    frame.exp_strategy[block][channel] = row[block];
                }
            }
        }
        if self.lfe {
            for block in 0..blocks {
                frame.exp_strategy[block][LFE] = reader.bits(1) as u8;
            }
        }
        if header.stream_type == 0 {
            let converter = blocks == 6 || reader.bit();
            if converter {
                reader.skip(5 * fbw);
            }
        }
        // Transformée hybride adaptative : seulement si les exposants ne sont transmis qu'une fois.
        for channel in &mut self.channels {
            channel.aht = false;
        }
        self.cpl_aht = false;
        if aht_syntax {
            let coupled_blocks = frame.cpl_in_use.iter().filter(|&&used| used).count();
            let cpl_regions = (0..6)
                .filter(|&block| frame.cpl_strategy[block] || frame.exp_strategy[block][CPL] != REUSE)
                .count();
            if coupled_blocks == 6 && cpl_regions == 1 {
                self.cpl_aht = reader.bit();
            }
            for channel in 0..fbw {
                let regions = (0..6).filter(|&block| frame.exp_strategy[block][channel] != REUSE).count();
                if regions == 1 {
                    self.channels[channel].aht = reader.bit();
                }
            }
            if self.lfe {
                let regions = (0..6).filter(|&block| frame.exp_strategy[block][LFE] != REUSE).count();
                if regions == 1 {
                    self.channels[LFE].aht = reader.bit();
                }
            }
        }
        self.channels[CPL].aht = self.cpl_aht;
        if frame.snr_strategy == 0 {
            frame.frame_csnr = reader.bits(6);
            frame.frame_fsnr = reader.bits(4);
        }
        if transient {
            for _ in 0..fbw {
                if reader.bit() {
                    reader.skip(18);
                }
            }
        }
        for channel in 0..fbw {
            self.channels[channel].spx_factors.attenuation = if attenuation_syntax && reader.bit() {
                Some(reader.bits(5) as u8)
            } else {
                None
            };
        }
        if blocks > 1 && reader.bit() {
            let words = header.frame_len / 2;
            let log = usize::BITS - (words - 1).leading_zeros();
            reader.skip((blocks - 1) * (4 + log as usize));
        }
        for channel in &mut self.channels {
            channel.first_cpl_coords = true;
            channel.first_spx_coords = true;
        }
        self.frame.first_cpl_leak = true;
        Ok(())
    }

    fn decode_block(
        &mut self,
        reader: &mut Ac3BitReader<'_>,
        block: usize,
        tools: &mut SharedTools,
        outputs: &mut [Vec<f32>],
        map: &[Option<usize>; 6],
    ) -> io::Result<()> {
        let (eac3, fbw, acmod) = (self.eac3, self.fbw, self.acmod);
        for channel in 0..fbw {
            self.channels[channel].block_switch = (!eac3 || self.frame.block_switch_syntax) && reader.bit();
        }
        for channel in 0..fbw {
            self.channels[channel].dither = if !eac3 || self.frame.dither_syntax { reader.bit() } else { true };
        }
        for index in 0..if acmod == 0 { 2 } else { 1 } {
            if reader.bit() {
                self.dynrng[index] = reader.bits(8) as u8;
            } else if block == 0 {
                self.dynrng[index] = 0;
            }
        }
        if eac3 {
            if block == 0 || reader.bit() {
                self.read_spx_strategy(reader, block)?;
            }
            if self.spx_in_use {
                self.read_spx_coordinates(reader)?;
            }
        }

        // Stratégie et coordonnées de couplage.
        let (strategy, in_use) = if eac3 {
            (self.frame.cpl_strategy[block], self.frame.cpl_in_use[block])
        } else {
            let strategy = reader.bit();
            (strategy, if strategy { reader.bit() } else { self.cpl_in_use })
        };
        if !eac3 && block == 0 && !strategy {
            return Err(invalid_data("Stratégie de couplage absente du bloc 0"));
        }
        if strategy {
            if in_use {
                self.read_coupling_strategy(reader, block)?;
            } else {
                for channel in &mut self.channels[..fbw] {
                    channel.coupled = false;
                    channel.first_cpl_coords = true;
                }
                self.frame.first_cpl_leak = true;
                self.phase_in_use = false;
            }
            self.cpl_in_use = in_use;
        }
        if self.cpl_in_use {
            self.read_coupling_coordinates(reader)?;
        }

        // Rematriçage.
        if acmod == 2 && ((eac3 && block == 0) || reader.bit()) {
            self.remat_bands = if self.cpl_in_use {
                match self.cpl_begin {
                    0 => 2,
                    1 | 2 => 3,
                    _ => 4,
                }
            } else if self.spx_in_use && self.spx_begin_code < 2 {
                3
            } else {
                4
            };
            for band in 0..self.remat_bands {
                self.remat[band] = reader.bit();
            }
        }

        // Stratégies d'exposants et largeur de bande.
        let cpl_strategy = if !self.cpl_in_use {
            REUSE
        } else if eac3 {
            self.frame.exp_strategy[block][CPL]
        } else {
            reader.bits(2) as u8
        };
        self.channels[CPL].strategy = cpl_strategy;
        for channel in 0..fbw {
            self.channels[channel].strategy =
                if eac3 { self.frame.exp_strategy[block][channel] } else { reader.bits(2) as u8 };
        }
        if self.lfe {
            self.channels[LFE].strategy =
                if eac3 { self.frame.exp_strategy[block][LFE] } else { reader.bits(1) as u8 };
        }
        if block == 0
            && (self.channels[..fbw].iter().any(|channel| channel.strategy == REUSE)
                || (self.lfe && self.channels[LFE].strategy == REUSE)
                || (self.cpl_in_use && cpl_strategy == REUSE))
        {
            return Err(invalid_data("Réutilisation d'exposants dans le bloc 0"));
        }
        let cpl_start = 37 + 12 * self.cpl_begin;
        let cpl_stop = 37 + 12 * self.cpl_end;
        for index in 0..fbw {
            let channel = &mut self.channels[index];
            if channel.strategy == REUSE {
                continue;
            }
            channel.end = if channel.coupled {
                cpl_start
            } else if channel.spx {
                self.spx.begin
            } else {
                let code = reader.bits(6) as usize;
                if code > 60 {
                    return Err(invalid_data("Largeur de bande AC-3 invalide"));
                }
                (code + 12) * 3 + 37
            };
        }

        // Exposants.
        if self.cpl_in_use && cpl_strategy != REUSE {
            let size = 1 << (cpl_strategy - 1);
            let absolute = (reader.bits(4) as i32) << 1;
            let channel = &mut self.channels[CPL];
            channel.start = cpl_start;
            channel.end = cpl_stop;
            decode_exponents(reader, (cpl_stop - cpl_start) / (3 * size), size, absolute, &mut channel.exponents[cpl_start..])?;
            channel.reallocate = true;
        }
        for index in 0..fbw {
            let channel = &mut self.channels[index];
            if channel.strategy == REUSE {
                continue;
            }
            let size = 1usize << (channel.strategy - 1);
            let groups = (channel.end + 3 * size - 4) / (3 * size);
            let absolute = reader.bits(4);
            channel.exponents[0] = absolute as u8;
            decode_exponents(reader, groups, size, absolute as i32, &mut channel.exponents[1..])?;
            reader.skip(2); // gainrng
            channel.reallocate = true;
        }
        if self.lfe && self.channels[LFE].strategy != REUSE {
            let channel = &mut self.channels[LFE];
            let absolute = reader.bits(4);
            channel.exponents[0] = absolute as u8;
            decode_exponents(reader, 2, 1, absolute as i32, &mut channel.exponents[1..])?;
            channel.reallocate = true;
        }

        // Paramètres de l'allocation de bits.
        let mut changed = eac3 && block == 0;
        if !eac3 || self.frame.bit_allocation_syntax {
            if reader.bit() {
                let codes = [reader.bits(2), reader.bits(2), reader.bits(2), reader.bits(2), reader.bits(3)];
                self.params.set_codes(codes[0], codes[1], codes[2], codes[3], codes[4]);
                changed = true;
            } else if block == 0 {
                return Err(invalid_data("Paramètres d'allocation absents du bloc 0"));
            }
        } else {
            self.params.set_codes(2, 1, 1, 2, 7);
        }
        changed |= self.read_snr_offsets(reader, block)?;
        if eac3 && self.stream_type == 0 && reader.bit() {
            reader.skip(10); // convsnroffst
        }
        if self.cpl_in_use {
            let present = if eac3 && self.frame.first_cpl_leak {
                self.frame.first_cpl_leak = false;
                true
            } else {
                reader.bit()
            };
            if present {
                self.cpl_leak = (reader.bits(3) as i32, reader.bits(3) as i32);
                self.channels[CPL].reallocate = true;
            }
        }
        if (!eac3 || self.frame.delta_syntax) && reader.bit() {
            self.read_delta_allocation(reader)?;
            changed = true;
        } else if block == 0 {
            for channel in &mut self.channels {
                channel.delta.active = false;
            }
        }
        if (!eac3 || self.frame.skip_syntax) && reader.bit() {
            let length = reader.bits(9) as usize;
            reader.skip(length * 8);
        }

        // Allocation de bits.
        let mut indices = [0usize; 7];
        let mut count = 0;
        for index in 0..fbw {
            indices[count] = index;
            count += 1;
        }
        if self.cpl_in_use {
            indices[count] = CPL;
            count += 1;
        }
        if self.lfe {
            indices[count] = LFE;
            count += 1;
        }
        for &index in &indices[..count] {
            let channel = &mut self.channels[index];
            if !(changed || channel.reallocate) {
                continue;
            }
            channel.reallocate = false;
            let allocation = ChannelAllocation {
                start: if index == CPL { channel.start } else { 0 },
                end: channel.end,
                snr_offset: channel.snr_offset,
                fast_gain: channel.fast_gain,
                leak: (index == CPL).then_some(self.cpl_leak),
                lfe: index == LFE,
                delta: &channel.delta,
            };
            let table = if channel.aht { &HEBAP_TAB } else { &BAP_TAB };
            if !tools.allocator.allocate(&channel.exponents, &self.params, &allocation, table, &mut channel.bap) {
                return Err(invalid_data("Allocation delta AC-3 invalide"));
            }
        }

        self.read_block_mantissas(reader, block, tools)?;
        if reader.overrun() {
            return Err(invalid_data("Bloc AC-3 au-delà de la trame"));
        }
        if self.ffmpeg_compat {
            self.ffmpeg_delay_quirk();
        }
        self.reconstruct(block, tools, outputs, map);
        Ok(())
    }

    fn read_snr_offsets(&mut self, reader: &mut Ac3BitReader<'_>, block: usize) -> io::Result<bool> {
        let (eac3, fbw) = (self.eac3, self.fbw);
        let offset = |coarse: u32, fine: u32| (((coarse as i32 - 15) << 4) + fine as i32) << 2;
        let mut changed = false;
        if eac3 && self.frame.snr_strategy == 0 {
            let value = offset(self.frame.frame_csnr, self.frame.frame_fsnr);
            for channel in &mut self.channels {
                changed |= channel.snr_offset != value;
                channel.snr_offset = value;
            }
        } else if (eac3 && block == 0) || reader.bit() {
            let coarse = reader.bits(6);
            if eac3 {
                if self.frame.snr_strategy == 1 {
                    let value = offset(coarse, reader.bits(4));
                    for channel in &mut self.channels {
                        channel.snr_offset = value;
                    }
                } else {
                    if self.cpl_in_use {
                        self.channels[CPL].snr_offset = offset(coarse, reader.bits(4));
                    }
                    for index in 0..fbw {
                        self.channels[index].snr_offset = offset(coarse, reader.bits(4));
                    }
                    if self.lfe {
                        self.channels[LFE].snr_offset = offset(coarse, reader.bits(4));
                    }
                }
            } else {
                if self.cpl_in_use {
                    self.channels[CPL].snr_offset = offset(coarse, reader.bits(4));
                    self.channels[CPL].fast_gain = FAST_GAIN[reader.bits(3) as usize];
                }
                for index in 0..fbw {
                    self.channels[index].snr_offset = offset(coarse, reader.bits(4));
                    self.channels[index].fast_gain = FAST_GAIN[reader.bits(3) as usize];
                }
                if self.lfe {
                    self.channels[LFE].snr_offset = offset(coarse, reader.bits(4));
                    self.channels[LFE].fast_gain = FAST_GAIN[reader.bits(3) as usize];
                }
            }
            changed = true;
        } else if !eac3 && block == 0 {
            return Err(invalid_data("Décalages SNR absents du bloc 0"));
        }
        if eac3 {
            let codes = self.frame.fast_gain_syntax && reader.bit();
            let mut gain = |channel: &mut Channel, reader: &mut Ac3BitReader<'_>| -> io::Result<()> {
                let value = if codes { FAST_GAIN[reader.bits(3) as usize] } else { FAST_GAIN[4] };
                changed |= channel.fast_gain != value;
                channel.fast_gain = value;
                Ok(())
            };
            if self.cpl_in_use {
                gain(&mut self.channels[CPL], reader)?;
            }
            for index in 0..fbw {
                gain(&mut self.channels[index], reader)?;
            }
            if self.lfe {
                gain(&mut self.channels[LFE], reader)?;
            }
        }
        Ok(changed)
    }

    fn read_delta_allocation(&mut self, reader: &mut Ac3BitReader<'_>) -> io::Result<()> {
        let fbw = self.fbw;
        let mut modes = [2u32; 7];
        if self.cpl_in_use {
            modes[CPL] = reader.bits(2);
        }
        for mode in &mut modes[..fbw] {
            *mode = reader.bits(2);
        }
        let mut order = [0usize; 6];
        let mut count = 0;
        if self.cpl_in_use {
            order[0] = CPL;
            count = 1;
        }
        for index in 0..fbw {
            order[count] = index;
            count += 1;
        }
        for &index in &order[..count] {
            let delta = &mut self.channels[index].delta;
            match modes[index] {
                0 => {}
                1 => {
                    delta.active = true;
                    delta.segments = reader.bits(3) as usize + 1;
                    for segment in 0..delta.segments {
                        delta.offsets[segment] = reader.bits(5) as u8;
                        delta.lengths[segment] = reader.bits(4) as u8;
                        delta.values[segment] = reader.bits(3) as u8;
                    }
                }
                2 => delta.active = false,
                _ => return Err(invalid_data("Allocation delta AC-3 réservée")),
            }
        }
        Ok(())
    }

    fn read_spx_strategy(&mut self, reader: &mut Ac3BitReader<'_>, block: usize) -> io::Result<()> {
        let fbw = self.fbw;
        self.spx_in_use = reader.bit();
        if !self.spx_in_use {
            for channel in &mut self.channels[..fbw] {
                channel.spx = false;
                channel.first_spx_coords = true;
            }
            return Ok(());
        }
        if self.acmod == 1 {
            self.channels[0].spx = true;
        } else {
            for channel in &mut self.channels[..fbw] {
                channel.spx = reader.bit();
            }
        }
        let start = reader.bits(2) as usize;
        let begin_code = reader.bits(3);
        let end_code = reader.bits(3);
        let begin = if begin_code < 6 { begin_code + 2 } else { begin_code * 2 - 3 } as usize;
        let end = if end_code < 3 { end_code + 5 } else { end_code * 2 + 3 } as usize;
        if start >= begin || begin >= end {
            return Err(invalid_data("Bornes d'extension spectrale invalides"));
        }
        self.spx_begin_code = begin_code;
        if reader.bit() {
            for band in begin + 1..end {
                self.spx_struct[band - begin] = reader.bit();
            }
        } else if block == 0 {
            for band in begin + 1..end {
                self.spx_struct[band - begin] = DEFAULT_SPX_STRUCT[band];
            }
        }
        self.spx.copy_start = 25 + 12 * start;
        self.spx.begin = 25 + 12 * begin;
        self.spx.end = 25 + 12 * end;
        self.spx.count = band_sizes(&self.spx_struct, end - begin, &mut self.spx.sizes);
        Ok(())
    }

    fn read_spx_coordinates(&mut self, reader: &mut Ac3BitReader<'_>) -> io::Result<()> {
        let spx = self.spx;
        for channel in &mut self.channels[..self.fbw] {
            if !channel.spx {
                channel.first_spx_coords = true;
                continue;
            }
            let present = channel.first_spx_coords || reader.bit();
            channel.first_spx_coords = false;
            if !present {
                continue;
            }
            let blend = reader.bits(5) as f32 / 32.0;
            let master = reader.bits(2) as usize * 3;
            let mut bin = spx.begin;
            for band in 0..spx.count {
                let size = usize::from(spx.sizes[band]);
                let (noise, signal) = blend_factors(bin, size, spx.end, blend);
                bin += size;
                let exponent = reader.bits(4) as usize;
                let mantissa = reader.bits(2);
                let mantissa = if exponent == 15 { mantissa * 2 } else { mantissa + 4 };
                let coordinate = mantissa as f32 * 4.0 * POW2_NEG[exponent + master];
                channel.spx_factors.noise[band] = noise * coordinate;
                channel.spx_factors.signal[band] = signal * coordinate;
            }
        }
        Ok(())
    }

    fn read_coupling_strategy(&mut self, reader: &mut Ac3BitReader<'_>, block: usize) -> io::Result<()> {
        let (eac3, fbw) = (self.eac3, self.fbw);
        if eac3 && reader.bit() {
            return Err(unsupported("Couplage amélioré E-AC-3 non pris en charge"));
        }
        if eac3 && self.acmod == 2 {
            self.channels[0].coupled = true;
            self.channels[1].coupled = true;
        } else {
            for channel in &mut self.channels[..fbw] {
                channel.coupled = reader.bit();
            }
        }
        self.phase_in_use = self.acmod == 2 && reader.bit();
        let begin = reader.bits(4) as i32;
        let end = if eac3 && self.spx_in_use {
            let code = self.spx_begin_code as i32;
            if code < 6 { code - 2 } else { code * 2 - 7 }
        } else {
            reader.bits(4) as i32
        };
        let subbands = 3 + end - begin;
        if subbands < 1 {
            return Err(invalid_data("Bornes de couplage invalides"));
        }
        let subbands = subbands as usize;
        if !eac3 || reader.bit() {
            self.cpl_struct[0] = false;
            for band in 1..subbands {
                self.cpl_struct[band] = reader.bit();
            }
        } else if block == 0 {
            for band in 0..subbands {
                self.cpl_struct[band] = DEFAULT_CPL_STRUCT[(begin as usize + band).min(17)];
            }
        }
        self.cpl_begin = begin as usize;
        self.cpl_end = (end + 3) as usize;
        if self.cpl_end > 18 {
            return Err(invalid_data("Bornes de couplage invalides"));
        }
        self.cpl_bands = band_sizes(&self.cpl_struct, subbands, &mut self.cpl_band_sizes);
        Ok(())
    }

    fn read_coupling_coordinates(&mut self, reader: &mut Ac3BitReader<'_>) -> io::Result<()> {
        let (eac3, fbw, bands) = (self.eac3, self.fbw, self.cpl_bands);
        let mut any = false;
        for channel in &mut self.channels[..fbw] {
            if !channel.coupled {
                channel.first_cpl_coords = true;
                continue;
            }
            let present = if eac3 && channel.first_cpl_coords { true } else { reader.bit() };
            if !present && channel.first_cpl_coords {
                return Err(invalid_data("Coordonnées de couplage absentes"));
            }
            channel.first_cpl_coords = false;
            if !present {
                continue;
            }
            any = true;
            let master = reader.bits(2) as usize * 3;
            for band in 0..bands {
                let exponent = reader.bits(4) as usize;
                let mantissa = reader.bits(4) as f32;
                let value = if exponent == 15 { mantissa / 16.0 } else { (mantissa + 16.0) / 32.0 };
                channel.cpl_coords[band] = value * POW2_NEG[exponent + master] * 8.0;
            }
        }
        if self.acmod == 2 && any {
            for band in 0..bands {
                self.phase[band] = self.phase_in_use && reader.bit();
            }
        }
        Ok(())
    }

    fn read_block_mantissas(&mut self, reader: &mut Ac3BitReader<'_>, block: usize, tools: &mut SharedTools) -> io::Result<()> {
        tools.groups.reset();
        let mut got_cpl = false;
        for index in 0..self.fbw {
            self.read_channel_mantissas(reader, block, index, tools)?;
            if self.cpl_in_use && self.channels[index].coupled && !got_cpl {
                self.read_channel_mantissas(reader, block, CPL, tools)?;
                got_cpl = true;
            }
        }
        if self.lfe {
            self.read_channel_mantissas(reader, block, LFE, tools)?;
        }
        Ok(())
    }

    fn read_channel_mantissas(
        &mut self,
        reader: &mut Ac3BitReader<'_>,
        block: usize,
        index: usize,
        tools: &mut SharedTools,
    ) -> io::Result<()> {
        let channel = &mut self.channels[index];
        let start = if index == CPL { channel.start } else { 0 };
        let end = channel.end;
        if channel.aht {
            if block == 0 {
                read_aht_mantissas(reader, &channel.bap, start, end, &mut tools.random, &mut channel.pre, self.ffmpeg_compat)?;
            }
            for bin in start..end {
                channel.coefficients[bin] = channel.pre[bin][block] * POW2_NEG[usize::from(channel.exponents[bin])];
            }
            return Ok(());
        }
        let dither = index == CPL || (index < LFE && channel.dither);
        read_mantissas(
            reader,
            &channel.bap,
            &channel.exponents,
            start,
            end,
            dither,
            &mut tools.random,
            &mut tools.groups,
            &mut channel.coefficients,
        )
    }

    /// Reproduit un défaut de FFmpeg (hors norme) : au premier bloc dont les canaux
    /// mélangent transformées longues et courtes, FFmpeg « remonte » des retards jamais
    /// mixés et écrase ainsi le recouvrement de certains canaux (droit := gauche en stéréo,
    /// surrounds mis à zéro…). Utilisé uniquement pour vérifier tout le reste à l'identique.
    fn ffmpeg_delay_quirk(&mut self) {
        let fbw = self.fbw;
        if !self.quirk_pending || fbw < 2 {
            return;
        }
        let first = self.channels[0].block_switch;
        if self.channels[1..fbw].iter().all(|channel| channel.block_switch == first) {
            return;
        }
        self.quirk_pending = false;
        let copy = |channels: &mut Vec<Channel>, from: usize, to: usize| {
            channels[to].delay = channels[from].delay;
        };
        let zero = |channels: &mut Vec<Channel>, index: usize| channels[index].delay = [0.0; 256];
        let channels = &mut self.channels;
        match self.acmod {
            0 | 2 => copy(channels, 0, 1),
            4 => zero(channels, 2),
            6 => {
                zero(channels, 3);
                zero(channels, 2);
            }
            3 | 5 | 7 => {
                if self.acmod == 7 {
                    zero(channels, 4);
                }
                if self.acmod >= 5 {
                    zero(channels, 3);
                }
                copy(channels, 1, 2);
                zero(channels, 1);
            }
            _ => {}
        }
    }

    /// Découplage, rematriçage, gain, extension spectrale et transformée inverse d'un bloc.
    fn reconstruct(&mut self, block: usize, tools: &mut SharedTools, outputs: &mut [Vec<f32>], map: &[Option<usize>; 6]) {
        let fbw = self.fbw;
        let (cpl_start, cpl_stop) = (self.channels[CPL].start, self.channels[CPL].end);
        if self.cpl_in_use {
            let (left, right) = self.channels.split_at_mut(CPL);
            let coupling = &right[0];
            for (index, channel) in left[..fbw].iter_mut().enumerate() {
                if !channel.coupled {
                    continue;
                }
                let mut bin = cpl_start;
                for band in 0..self.cpl_bands {
                    let size = usize::from(self.cpl_band_sizes[band]);
                    let mut factor = channel.cpl_coords[band];
                    if index == 1 && self.acmod == 2 && self.phase_in_use && self.phase[band] {
                        factor = -factor;
                    }
                    for position in bin..(bin + size).min(cpl_stop) {
                        channel.coefficients[position] = coupling.coefficients[position] * factor;
                    }
                    bin += size;
                }
                // Dither du canal de couplage retiré des canaux qui n'en veulent pas.
                if !channel.dither {
                    for position in cpl_start..cpl_stop {
                        if coupling.bap[position] == 0 {
                            channel.coefficients[position] = 0.0;
                        }
                    }
                }
            }
        }
        for channel in &mut self.channels[..fbw] {
            let end = if channel.coupled && self.cpl_in_use { cpl_stop } else { channel.end };
            channel.coefficients[end.min(256)..].fill(0.0);
        }
        if self.lfe {
            self.channels[LFE].coefficients[7..].fill(0.0);
        }
        if self.acmod == 2 {
            let end = self.channels[0].end.min(self.channels[1].end);
            let (left, right) = self.channels.split_at_mut(1);
            let (left, right) = (&mut left[0].coefficients, &mut right[0].coefficients);
            for band in 0..self.remat_bands {
                if !self.remat[band] {
                    continue;
                }
                for bin in REMATRIX_BANDS[band]..REMATRIX_BANDS[band + 1].min(end) {
                    let (l, r) = (left[bin], right[bin]);
                    left[bin] = l + r;
                    right[bin] = l - r;
                }
            }
        }
        if self.drc_scale != 0.0 {
            let gains = [
                dynamic_range_gain(self.dynrng[0], self.drc_scale),
                dynamic_range_gain(self.dynrng[if self.acmod == 0 { 1 } else { 0 }], self.drc_scale),
            ];
            for index in 0..fbw + usize::from(self.lfe) {
                let channel = if index == fbw { LFE } else { index };
                let gain = gains[usize::from(self.acmod == 0 && index == 1)];
                for value in &mut self.channels[channel].coefficients {
                    *value *= gain;
                }
            }
        }
        if self.spx_in_use {
            for channel in &mut self.channels[..fbw] {
                if channel.spx {
                    apply_spectral_extension(&self.spx, &channel.spx_factors, &mut tools.random, &mut channel.coefficients);
                }
            }
        }
        let offset = block * 256;
        for coded in 0..fbw + usize::from(self.lfe) {
            let channel = &mut self.channels[if coded == fbw { LFE } else { coded }];
            let target = match map[coded].and_then(|plane| outputs.get_mut(plane)) {
                Some(plane) => &mut plane[offset..offset + 256],
                None => &mut self.scratch[..],
            };
            let short = channel.block_switch && coded < fbw;
            tools.imdct.transform(&channel.coefficients, short, &mut channel.delay, target);
        }
    }
}
