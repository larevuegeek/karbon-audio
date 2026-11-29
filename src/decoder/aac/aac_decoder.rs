//! Décodeur AAC (MPEG-2/MPEG-4 AAC LC, mono à 7.1) alimenté en paquets raw_data_block par le
//! lecteur de conteneur. Sortie flottante planaire, canaux rangés dans l'ordre WAV/SMPTE
//! (avant gauche, avant droit, centre, LFE, arrière, centres avant, centre arrière, côtés).
//!
//! Les éléments sont d'abord tous lus et transformés dans le domaine spectral ; la synthèse,
//! qui fait évoluer l'état de recouvrement, n'a lieu que si le paquet entier est valide.
//!
//! HE-AAC : quand le SBR est actif, chaque élément sort à la fréquence double (2048 ou 1920
//! échantillons par paquet, ou la fréquence du cœur en SBR sous-échantillonné) et un élément
//! mono porteur de Parametric Stereo sort en stéréo. Signalisation explicite (hiérarchique ou
//! 0x2B7/0x548) lue dans l'AudioSpecificConfig ; signalisation implicite détectée sur le
//! premier paquet (`detect_implicit_sbr`), comme FFmpeg : une extension SBR dans un élément FIL
//! d'un flux annoncé sans SBR fait passer toute la sortie en HE-AAC dès ce premier paquet, et
//! un flux mono devient stéréo (PS possible). Un SBR apparu plus tard est ignoré.

use super::aac_config::{AudioSpecificConfig, OBJECT_LC, OBJECT_MAIN, ProgramConfig};
use super::aac_filterbank::{Filterbank, SynthesisBuffers, filterbank};
use super::aac_huffman::{Codebooks, codebooks};
use super::aac_ics::{
    ChannelStream, IcsInfo, INTENSITY_HCB, INTENSITY_HCB2, Lcg, NOISE_HCB, ZERO_HCB, band_slot,
    intensity_scale, MAX_BAND_SLOTS,
};
use super::aac_sbr::{SbrConfig, SbrElement, SbrElementKind};
use super::aac_tables::{BandTables, band_tables};
use super::aac_tns::TNS_MAX_ORDER;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{
    AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data, unsupported,
};
use std::io;

const ID_SCE: u32 = 0;
const ID_CPE: u32 = 1;
const ID_CCE: u32 = 2;
const ID_LFE: u32 = 3;
const ID_DSE: u32 = 4;
const ID_PCE: u32 = 5;
const ID_FIL: u32 = 6;

const EXT_SBR_DATA: u32 = 13;
const EXT_SBR_DATA_CRC: u32 = 14;
/// Zéros lus au-delà du paquet par l'extension SBR, comme le remplissage de la référence.
const SBR_PADDING: usize = 64;
/// Plus grand bloc brut : 6144 bits par canal, 48 canaux au plus.
const MAX_PACKET: usize = 768 * 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ElementKind {
    Single = 0,
    Pair = 1,
    Lfe = 2,
}

/// Haut-parleurs, dans l'ordre de sortie WAV/SMPTE.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Speaker {
    FrontLeft,
    FrontRight,
    FrontCenter,
    Lfe,
    BackLeft,
    BackRight,
    FrontLeftCenter,
    FrontRightCenter,
    BackCenter,
    SideLeft,
    SideRight,
    Other,
}

/// Élément attendu du flux et canaux qu'il alimente.
struct ElementSlot {
    channels: [usize; 2],
    kind: ElementKind,
    /// Bruit PNS : un générateur par élément, comme Symphonia.
    lcg: Lcg,
    /// Reconstruction SBR de l'élément (HE-AAC).
    sbr: Option<Box<SbrElement>>,
}

struct ChannelState {
    stream: Box<ChannelStream>,
    coefficients: Vec<f32>,
    overlap: Vec<f32>,
    previous_shape: bool,
    plane: usize,
    decoded: bool,
}

pub struct AacDecoder {
    config: AudioSpecificConfig,
    spec: AudioSpec,
    tables: BandTables,
    filterbank: &'static Filterbank,
    books: &'static Codebooks,
    max_tns_order: usize,
    slots: Vec<ElementSlot>,
    /// Pour chaque type d'élément, les index de `slots` dans l'ordre d'apparition.
    lookup: [Vec<usize>; 3],
    channels: Vec<ChannelState>,
    /// Canaux lus puis écartés : éléments sans place dans la configuration, CCE.
    discard: [Box<ChannelStream>; 2],
    /// Coefficients des canaux écartés.
    discard_coefficients: Vec<f32>,
    ms_used: [bool; MAX_BAND_SLOTS],
    planes: Vec<Vec<f32>>,
    buffers: SynthesisBuffers,
    sbr_detected: bool,
    /// Octets lus par le dernier bloc brut, jusqu'à l'élément END aligné sur l'octet.
    consumed: usize,
    /// Rendu HE-AAC actif.
    sbr: Option<SbrConfig>,
    /// Échantillons du cœur avant SBR, un tampon par canal (HE-AAC seulement).
    core: Vec<Vec<f32>>,
    /// Échantillons rendus par canal et par paquet.
    output_frames: usize,
    /// Aucune signalisation explicite : un SBR implicite peut encore être détecté.
    implicit_sbr: bool,
    /// Fin du paquet suivie de zéros, lue par l'extension SBR (HE-AAC seulement).
    sbr_payload: Vec<u8>,
}

/// Éléments et haut-parleurs d'une configuration normalisée (ISO/IEC 14496-3, tableau 1.19).
fn standard_layout(configuration: u8) -> Option<Vec<(ElementKind, [Speaker; 2])>> {
    use ElementKind::*;
    use Speaker::*;
    let center = (Single, [FrontCenter, Other]);
    let front = (Pair, [FrontLeft, FrontRight]);
    let lfe = (ElementKind::Lfe, [Speaker::Lfe, Other]);
    Some(match configuration {
        1 => vec![center],
        2 => vec![front],
        3 => vec![center, front],
        4 => vec![center, front, (Single, [BackCenter, Other])],
        5 => vec![center, front, (Pair, [BackLeft, BackRight])],
        6 => vec![center, front, (Pair, [BackLeft, BackRight]), lfe],
        7 => vec![
            center,
            (Pair, [FrontLeftCenter, FrontRightCenter]),
            front,
            (Pair, [BackLeft, BackRight]),
            lfe,
        ],
        11 => vec![center, front, (Pair, [SideLeft, SideRight]), (Single, [BackCenter, Other]), lfe],
        12 => vec![center, front, (Pair, [SideLeft, SideRight]), (Pair, [BackLeft, BackRight]), lfe],
        _ => return None,
    })
}

/// Éléments d'un PCE : avant (du centre vers l'extérieur), côtés, arrière, LFE.
fn program_layout(program: &ProgramConfig) -> Vec<(ElementKind, [Speaker; 2])> {
    use Speaker::*;
    let mut layout = Vec::new();
    let front_pairs = program.front().iter().filter(|element| element.is_pair).count();
    let mut pair_index = 0;
    for element in program.front() {
        if element.is_pair {
            let wide = front_pairs >= 2 && pair_index == 0;
            pair_index += 1;
            let speakers = if wide { [FrontLeftCenter, FrontRightCenter] } else { [FrontLeft, FrontRight] };
            layout.push((ElementKind::Pair, speakers));
        } else {
            layout.push((ElementKind::Single, [FrontCenter, Other]));
        }
    }
    for element in program.side() {
        layout.push(if element.is_pair {
            (ElementKind::Pair, [SideLeft, SideRight])
        } else {
            (ElementKind::Single, [Other, Other])
        });
    }
    for element in program.back() {
        layout.push(if element.is_pair {
            (ElementKind::Pair, [BackLeft, BackRight])
        } else {
            (ElementKind::Single, [BackCenter, Other])
        });
    }
    for _ in program.lfe() {
        layout.push((ElementKind::Lfe, [Speaker::Lfe, Other]));
    }
    layout
}

/// Deux plans de sortie empruntés ensemble ; le second est vide s'il n'existe pas.
fn two_planes(planes: &mut [Vec<f32>], first: usize, second: usize) -> (&mut [f32], &mut [f32]) {
    if second <= first || second >= planes.len() {
        return match planes.get_mut(first) {
            Some(plane) => (plane.as_mut_slice(), &mut []),
            None => (&mut [], &mut []),
        };
    }
    let (low, high) = planes.split_at_mut(second);
    match (low.get_mut(first), high.first_mut()) {
        (Some(a), Some(b)) => (a.as_mut_slice(), b.as_mut_slice()),
        _ => (&mut [], &mut []),
    }
}

/// Deux canaux distincts empruntés ensemble.
fn pair_mut(channels: &mut [ChannelState], first: usize, second: usize) -> Option<(&mut ChannelState, &mut ChannelState)> {
    if first < second {
        let (low, high) = channels.split_at_mut(second);
        Some((low.get_mut(first)?, high.first_mut()?))
    } else if second < first {
        let (low, high) = channels.split_at_mut(first);
        let (second, first) = (low.get_mut(second)?, high.first_mut()?);
        Some((first, second))
    } else {
        None
    }
}

impl AacDecoder {
    /// Ouvre un décodeur depuis l'AudioSpecificConfig brut de l'esds.
    pub fn new(audio_specific_config: &[u8]) -> io::Result<Self> {
        Self::from_config(AudioSpecificConfig::parse(audio_specific_config)?)
    }

    /// Décodeur de la configuration : SBR et PS selon la signalisation explicite.
    pub fn from_config(config: AudioSpecificConfig) -> io::Result<Self> {
        let sbr = config.sbr;
        Self::build(config, sbr)
    }

    /// Cœur AAC seul, sans SBR ni PS, à la fréquence du cœur (comparaison avec Symphonia).
    #[cfg(any(test, feature = "compare-symphonia"))]
    pub fn core_only(audio_specific_config: &[u8]) -> io::Result<Self> {
        let mut decoder = Self::build(AudioSpecificConfig::parse(audio_specific_config)?, false)?;
        decoder.implicit_sbr = false;
        Ok(decoder)
    }

    /// Signalisation SBR implicite : si la configuration ne tranche pas et que `packet` (le
    /// premier paquet décodable du flux) porte une extension SBR, le décodeur est reconstruit
    /// en HE-AAC (fréquence de sortie doublée, stéréo depuis un flux mono). Rend vrai dans ce
    /// cas ; une erreur si le paquet est indécodable (l'appelant essaie le suivant).
    pub(crate) fn detect_implicit_sbr(&mut self, packet: &[u8]) -> io::Result<bool> {
        if !self.implicit_sbr {
            return Ok(false);
        }
        let mut probe = Self::build(self.config.clone(), false)?;
        probe.decode_frame(packet)?;
        // Comme la référence, seul un paquet portant un élément audio tranche.
        if !probe.channels.iter().any(|channel| channel.decoded) {
            return Err(invalid_data("Paquet AAC sans élément audio"));
        }
        if !probe.sbr_detected {
            self.implicit_sbr = false;
            return Ok(false);
        }
        *self = Self::build(self.config.clone(), true)?;
        self.implicit_sbr = false;
        Ok(true)
    }

    fn build(config: AudioSpecificConfig, sbr: bool) -> io::Result<Self> {
        if !config.is_supported() {
            return Err(unsupported("Type d'objet AAC non pris en charge (LC, Main ou LTP attendu)"));
        }
        let layout = match (&config.program_config, config.channel_configuration) {
            (Some(program), 0) => program_layout(program),
            (_, configuration) => standard_layout(configuration)
                .ok_or_else(|| unsupported("Configuration de canaux AAC non prise en charge"))?,
        };
        let frame_length = config.frame_length;
        let sbr_config = sbr.then(|| SbrConfig {
            rate: 2 * config.sample_rate,
            time_slots: frame_length / 64,
            // Fréquence d'extension égale à celle du cœur : SBR sous-échantillonné.
            downsampled: config.extension_sample_rate.is_some_and(|rate| rate <= config.sample_rate),
        });
        // PS : élément mono unique, PS signalé ou non exclu sur un cœur LC (comme FFmpeg).
        let parametric_stereo = sbr_config.is_some()
            && layout.len() == 1
            && layout[0].0 == ElementKind::Single
            && if config.ps_explicit { config.ps } else { config.object_type == OBJECT_LC };
        let mut slots = Vec::with_capacity(layout.len());
        let mut lookup: [Vec<usize>; 3] = Default::default();
        let mut speakers = Vec::new();
        for (kind, element_speakers) in &layout {
            let width = if *kind == ElementKind::Pair { 2 } else { 1 };
            let first = speakers.len();
            speakers.extend_from_slice(&element_speakers[..width]);
            lookup[*kind as usize].push(slots.len());
            let sbr_kind = match kind {
                ElementKind::Single => SbrElementKind::Single,
                ElementKind::Pair => SbrElementKind::Pair,
                ElementKind::Lfe => SbrElementKind::Lfe,
            };
            slots.push(ElementSlot {
                channels: [first, first + width - 1],
                kind: *kind,
                lcg: Lcg::default(),
                sbr: sbr_config.map(|sbr| Box::new(SbrElement::new(sbr, sbr_kind, parametric_stereo))),
            });
        }
        // Ordre de sortie : tri stable par haut-parleur.
        let mut order: Vec<usize> = (0..speakers.len()).collect();
        order.sort_by_key(|&channel| speakers[channel]);
        let mut channels: Vec<ChannelState> = (0..speakers.len())
            .map(|_| ChannelState {
                stream: ChannelStream::new(frame_length),
                coefficients: vec![0.0; frame_length],
                overlap: vec![0.0; frame_length],
                previous_shape: false,
                plane: 0,
                decoded: false,
            })
            .collect();
        for (plane, &channel) in order.iter().enumerate() {
            channels[channel].plane = plane;
        }
        if channels.is_empty() {
            return Err(invalid_data("Aucun canal AAC à décoder"));
        }
        let outputs = channels.len() + usize::from(parametric_stereo);
        let output_frames = sbr_config.map_or(frame_length, |sbr| sbr.output_frames());
        let spec = AudioSpec {
            sample_rate: match sbr_config {
                Some(sbr) if !sbr.downsampled => 2 * config.sample_rate,
                _ => config.sample_rate,
            },
            channels: outputs as u16,
            format: SampleFormat::Float,
        };
        Ok(Self {
            tables: band_tables(config.sample_rate, frame_length),
            filterbank: filterbank(frame_length),
            books: codebooks(),
            max_tns_order: if config.object_type == OBJECT_MAIN { TNS_MAX_ORDER } else { 12 },
            sbr_detected: config.sbr,
            consumed: 0,
            slots,
            lookup,
            planes: (0..outputs).map(|_| vec![0.0; output_frames]).collect(),
            core: match sbr_config {
                Some(_) => (0..channels.len()).map(|_| vec![0.0; frame_length]).collect(),
                None => Vec::new(),
            },
            sbr: sbr_config,
            output_frames,
            implicit_sbr: !config.sbr_explicit && sbr_config.is_none(),
            sbr_payload: match sbr_config {
                Some(_) => vec![0; MAX_PACKET + SBR_PADDING],
                None => Vec::new(),
            },
            channels,
            discard: [ChannelStream::new(frame_length), ChannelStream::new(frame_length)],
            discard_coefficients: vec![0.0; frame_length],
            ms_used: [false; MAX_BAND_SLOTS],
            buffers: SynthesisBuffers::new(frame_length),
            spec,
            config,
        })
    }

    /// Échantillons rendus par canal pour chaque paquet : 1024 ou 960 pour le cœur seul, le
    /// double avec SBR (sauf SBR sous-échantillonné).
    pub fn frame_length(&self) -> usize {
        self.output_frames
    }

    /// SBR annoncé par la configuration ou rencontré dans un élément FIL.
    #[cfg(test)]
    pub fn sbr_detected(&self) -> bool {
        self.sbr_detected
    }

    /// Reconstruction SBR active (sortie HE-AAC).
    pub fn sbr_active(&self) -> bool {
        self.sbr.is_some()
    }

    /// Dernière trame décodée, privée de ses `skip` premiers échantillons (après un déplacement).
    pub(crate) fn last_block(&mut self, skip: usize) -> AudioBlock<'_> {
        let frames = self.output_frames;
        let skip = skip.min(frames);
        if skip > 0 {
            for plane in &mut self.planes {
                plane.copy_within(skip..frames, 0);
            }
        }
        AudioBlock {
            spec: self.spec,
            frames: frames - skip,
            planes: AudioPlanes::Float(&self.planes),
        }
    }

    /// Octets consommés par le dernier `decode` (blocs bruts enchaînés d'un fichier ADIF).
    pub(crate) fn consumed(&self) -> usize {
        self.consumed
    }

    fn decode_frame(&mut self, packet: &[u8]) -> io::Result<()> {
        for channel in &mut self.channels {
            channel.decoded = false;
        }
        let mut seen = [0usize; 3];
        // Dernier élément porteur de canaux : l'extension SBR d'un FIL s'y rapporte.
        let mut previous: Option<usize> = None;
        let mut reader = BitReader::new(packet);
        while reader.remaining_bits() >= 3 {
            match reader.read_bits(3)? {
                id @ (ID_SCE | ID_LFE) => {
                    reader.read_bits(4)?;
                    let kind = if id == ID_SCE { ElementKind::Single } else { ElementKind::Lfe };
                    let slot = self.lookup[kind as usize].get(seen[kind as usize]).copied();
                    seen[kind as usize] += 1;
                    self.decode_single(&mut reader, slot)?;
                    previous = slot;
                }
                ID_CPE => {
                    reader.read_bits(4)?;
                    let slot = self.lookup[ElementKind::Pair as usize].get(seen[1]).copied();
                    seen[1] += 1;
                    self.decode_pair(&mut reader, slot)?;
                    previous = slot;
                }
                ID_CCE => {
                    self.skip_coupling(&mut reader)?;
                    previous = None;
                }
                ID_DSE => {
                    reader.read_bits(4)?;
                    let align = reader.read_bit()?;
                    let mut count = reader.read_bits(8)? as usize;
                    if count == 255 {
                        count += reader.read_bits(8)? as usize;
                    }
                    if align {
                        reader.align_to_byte();
                    }
                    reader.skip_bits(count * 8)?;
                }
                ID_PCE => {
                    ProgramConfig::read(&mut reader)?;
                }
                ID_FIL => {
                    let mut count = reader.read_bits(4)? as usize;
                    if count == 15 {
                        count = 14 + reader.read_bits(8)? as usize;
                    }
                    if count > 0 {
                        let extension = reader.peek_bits(4);
                        if extension == EXT_SBR_DATA || extension == EXT_SBR_DATA_CRC {
                            self.sbr_detected = true;
                            let element = previous.and_then(|slot| self.slots[slot].sbr.as_mut());
                            if let Some(element) = element {
                                // Lecture possible au-delà du paquet : des zéros, comme la référence.
                                let position = reader.position() + 4;
                                let tail = packet.get(position / 8..).unwrap_or_default();
                                let length = tail.len().min(MAX_PACKET);
                                let buffer = &mut self.sbr_payload;
                                buffer[..length].copy_from_slice(&tail[..length]);
                                buffer[length..length + SBR_PADDING].fill(0);
                                let mut payload = BitReader::new(&buffer[..length + SBR_PADDING]);
                                payload.skip_bits(position % 8)?;
                                element.read_extension(&payload, count, extension == EXT_SBR_DATA_CRC);
                            }
                        }
                        reader.skip_bits(count * 8)?;
                    }
                }
                _ => break,
            }
        }
        self.consumed = reader.position().div_ceil(8).min(packet.len());
        self.synthesize();
        Ok(())
    }

    fn decode_single(&mut self, reader: &mut BitReader<'_>, slot: Option<usize>) -> io::Result<()> {
        let Some(slot) = slot else {
            return self.discard[0].read(reader, None, &self.tables, self.books, self.max_tns_order, &mut self.discard_coefficients);
        };
        let element = &mut self.slots[slot];
        let channel = &mut self.channels[element.channels[0]];
        channel.stream.read(reader, None, &self.tables, self.books, self.max_tns_order, &mut channel.coefficients)?;
        channel.stream.finish(&mut channel.coefficients, &mut element.lcg, &self.tables);
        apply_tns(channel, &self.tables);
        channel.decoded = true;
        Ok(())
    }

    fn decode_pair(&mut self, reader: &mut BitReader<'_>, slot: Option<usize>) -> io::Result<()> {
        let common = if reader.read_bit()? {
            let info = IcsInfo::read(reader, &self.tables)?;
            let mask = reader.read_bits(2)?;
            if mask == 3 {
                return Err(invalid_data("ms_mask_present AAC réservé"));
            }
            for group in 0..info.num_groups {
                for band in 0..info.max_sfb {
                    self.ms_used[band_slot(group, band)] = match mask {
                        0 => false,
                        1 => reader.read_bit()?,
                        _ => true,
                    };
                }
            }
            Some((info, mask))
        } else {
            None
        };
        let info = common.as_ref().map(|(info, _)| info);
        let (tables, books, order) = (&self.tables, self.books, self.max_tns_order);
        let Some(slot) = slot else {
            let [left, right] = &mut self.discard;
            let scratch = &mut self.discard_coefficients;
            left.read(reader, info, tables, books, order, scratch)?;
            return right.read(reader, info, tables, books, order, scratch);
        };
        let element = &mut self.slots[slot];
        let (left, right) = pair_mut(&mut self.channels, element.channels[0], element.channels[1])
            .ok_or_else(|| invalid_data("Paire de canaux AAC incohérente"))?;
        left.stream.read(reader, info, tables, books, order, &mut left.coefficients)?;
        right.stream.read(reader, info, tables, books, order, &mut right.coefficients)?;
        left.stream.finish(&mut left.coefficients, &mut element.lcg, tables);
        right.stream.finish(&mut right.coefficients, &mut element.lcg, tables);
        if let Some((info, mask)) = common {
            joint_stereo(left, right, &info, mask, &self.ms_used, tables);
        }
        apply_tns(left, tables);
        apply_tns(right, tables);
        left.decoded = true;
        right.decoded = true;
        Ok(())
    }

    /// coupling_channel_element : lu entièrement pour avancer dans le flux, sans effet.
    fn skip_coupling(&mut self, reader: &mut BitReader<'_>) -> io::Result<()> {
        reader.read_bits(4)?;
        let independent = reader.read_bit()?;
        let coupled = reader.read_bits(3)? as usize + 1;
        let mut gain_lists = 0;
        for _ in 0..coupled {
            gain_lists += 1;
            if reader.read_bit()? {
                reader.read_bits(4)?;
                let (left, right) = (reader.read_bit()?, reader.read_bit()?);
                if left && right {
                    gain_lists += 1;
                }
            } else {
                reader.read_bits(4)?;
            }
        }
        reader.read_bits(4)?; // cc_domain, gain_element_sign, gain_element_scale
        let stream = &mut self.discard[0];
        stream.read(reader, None, &self.tables, self.books, self.max_tns_order, &mut self.discard_coefficients)?;
        for _ in 1..gain_lists {
            let common_gain = independent || reader.read_bit()?;
            if common_gain {
                self.books.scalefactor.decode(reader)?;
                continue;
            }
            for group in 0..stream.info.num_groups {
                for band in 0..stream.info.max_sfb {
                    if stream.band_type[band_slot(group, band)] != ZERO_HCB {
                        self.books.scalefactor.decode(reader)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn synthesize(&mut self) {
        let he_aac = self.sbr.is_some();
        for (index, channel) in self.channels.iter_mut().enumerate() {
            // HE-AAC : le cœur sort dans son propre tampon, le SBR écrit les plans.
            let output = if he_aac { self.core.get_mut(index) } else { self.planes.get_mut(channel.plane) };
            let Some(output) = output else {
                continue;
            };
            if !channel.decoded {
                // Élément absent du paquet : seule la queue de la trame précédente sort.
                output.copy_from_slice(&channel.overlap);
                channel.overlap.fill(0.0);
                continue;
            }
            let info = channel.stream.info;
            self.filterbank.synthesize(
                &channel.coefficients,
                info.window_sequence,
                info.window_shape,
                channel.previous_shape,
                &mut channel.overlap,
                output,
                &mut self.buffers,
            );
            channel.previous_shape = info.window_shape;
        }
        if he_aac {
            self.render_sbr();
        }
    }

    /// Rendu SBR de chaque élément, du cœur vers les plans de sortie.
    fn render_sbr(&mut self) {
        for slot in &mut self.slots {
            let Some(sbr) = slot.sbr.as_mut() else {
                continue;
            };
            let [first, second] = slot.channels;
            let (Some(left), Some(right)) = (self.core.get(first), self.core.get(second)) else {
                continue;
            };
            let first_plane = self.channels[first].plane;
            let second_plane = match (sbr.outputs(), slot.kind) {
                (2, ElementKind::Pair) => self.channels[second].plane,
                // Parametric Stereo : le canal droit suit le canal mono.
                (2, _) => first_plane + 1,
                _ => usize::MAX,
            };
            let (a, b) = two_planes(&mut self.planes, first_plane, second_plane);
            sbr.render([left, right], [a, b]);
        }
    }
}

fn apply_tns(channel: &mut ChannelState, tables: &BandTables) {
    let stream = &channel.stream;
    if !stream.tns.present {
        return;
    }
    let info = &stream.info;
    let max_bands = if info.is_short() { tables.tns_max_short } else { tables.tns_max_long };
    stream.tns.apply(
        info,
        info.bands(tables),
        max_bands,
        info.window_length(tables),
        &mut channel.coefficients,
    );
}

/// Stéréo M/S et intensité (4.6.8), bande par bande. Une bande de bruit dans l'un des canaux
/// n'est pas matricée ; la bande d'intensité du canal droit recopie le gauche mis à l'échelle.
fn joint_stereo(
    left: &mut ChannelState,
    right: &mut ChannelState,
    info: &IcsInfo,
    mask: u32,
    ms_used: &[bool; MAX_BAND_SLOTS],
    tables: &BandTables,
) {
    let bands = info.bands(tables);
    let window_length = info.window_length(tables);
    let mut window = 0;
    for group in 0..info.num_groups {
        let windows = usize::from(info.group_length[group]);
        for band in 0..info.max_sfb {
            let slot = band_slot(group, band);
            let right_type = right.stream.band_type[slot];
            let left_type = left.stream.band_type[slot];
            let intensity = right_type == INTENSITY_HCB || right_type == INTENSITY_HCB2;
            if !intensity && (!ms_used[slot] || left_type == NOISE_HCB || right_type == NOISE_HCB) {
                continue;
            }
            let mut scale = 0.0;
            if intensity {
                scale = intensity_scale(&right.stream, slot);
                if mask == 1 && ms_used[slot] {
                    scale = -scale;
                }
            }
            let (start, end) = (usize::from(bands[band]), usize::from(bands[band + 1]));
            for offset in (window..window + windows).map(|window| window * window_length) {
                let range = offset + start..offset + end;
                let (Some(mid), Some(side)) = (
                    left.coefficients.get_mut(range.clone()),
                    right.coefficients.get_mut(range),
                ) else {
                    continue;
                };
                if intensity {
                    for (target, &source) in side.iter_mut().zip(mid.iter()) {
                        *target = source * scale;
                    }
                } else {
                    for (m, s) in mid.iter_mut().zip(side.iter_mut()) {
                        let (sum, difference) = (*m + *s, *m - *s);
                        *m = sum;
                        *s = difference;
                    }
                }
            }
        }
        window += windows;
    }
}

impl PacketDecoder for AacDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        self.decode_frame(packet)?;
        Ok(AudioBlock {
            spec: self.spec,
            frames: self.output_frames,
            planes: AudioPlanes::Float(&self.planes),
        })
    }

    /// Le SBR repart d'un état neuf et reprend au prochain en-tête (voir `SbrElement::restart`).
    fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.overlap.fill(0.0);
            channel.previous_shape = false;
        }
        for sbr in self.slots.iter_mut().filter_map(|slot| slot.sbr.as_mut()) {
            sbr.restart();
        }
    }

    fn restart(&mut self) {
        self.reset();
        for slot in &mut self.slots {
            slot.lcg = Lcg::default();
        }
    }
}
