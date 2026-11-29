//! Décodage d'un paquet normalisé (flux 16 bits gros-boutiste) : trame Core et ses extensions
//! (XCh, XXCh, X96 dans la trame), puis sous-flux d'extension DTS-HD (XXCh, XBR, X96, XLL),
//! dans l'ordre et selon les choix du décodeur de référence :
//! - avec une composante LBR (DTS Express) décodable : sa sortie flottante, prioritaire ;
//! - avec une trame XLL : sortie entière sans perte (le Core, s'il porte des canaux de
//!   l'XLL, est synthétisé en virgule fixe et lui sert de base) ;
//! - sinon, Core et extensions avec perte en flottant ; en entiers (virgule fixe) si l'actif
//!   annonce un XLL qui n'est pas (encore) décodable.
//!
//! La disposition de sortie (haut-parleurs, fréquence, format) est celle du premier paquet
//! décodé, ou du premier paquet XLL pour un flux qui en annonce ; un paquet de disposition
//! différente est rendu haut-parleur par haut-parleur (silence pour ceux qui manquent). Le
//! downmix n'est jamais appliqué ; seuls ceux que l'encodeur a incorporés sont retirés.
//!
//! Corruption (CRC des en-têtes d'extension, `dts_crc`) : une extension rejetée est ignorée
//! pour la trame, qui est rendue par la couche inférieure (Core et extensions avec perte, en
//! virgule fixe pour un flux sans perte) ; un sous-flux d'extension rejeté laisse le Core
//! seul. Un paquet sans couche décodable est une erreur, que `dts_decoder` masque.

use super::dts_core::{CoreDecoder, MAX_BLOCKS, MAX_CHANNELS};
use super::dts_exss::{
    EXSS_LBR, EXSS_SYNC, EXSS_X96, EXSS_XBR, EXSS_XLL, EXSS_XXCH, ExssAsset, ExssParser,
};
use super::dts_header::{CORE_SYNC, CoreHeader};
use super::dts_lbr::LbrDecoder;
use super::dts_speakers::{
    SPEAKER_C, SPEAKER_COUNT, SPEAKER_CS, SPEAKER_L, SPEAKER_LFE1, SPEAKER_LS, SPEAKER_LSS,
    SPEAKER_R, SPEAKER_RS, SPEAKER_RSS, SpeakerLayout,
};
use super::dts_x96::find_core_x96;
use super::dts_xll::{XllDecoder, XllStatus};
use super::dts_xll_filter::{CoreOutput, XllOutput};
use super::dts_xxch::{XxchInfo, find_core_xxch};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{AudioPlanes, invalid_data, unsupported};
use std::io;

const XCH_SYNC: u32 = 0x5A5A_5A5A;
/// Canal décodé k → plan de travail k.
const IDENTITY: [usize; MAX_CHANNELS] = [0, 1, 2, 3, 4, 5, 6, 7];
/// Paquets décodés au plus, à l'ouverture, en attendant la première trame XLL annoncée.
const XLL_WAIT: usize = 64;
/// Échantillons d'un paquet au plus : trame XLL de 2^16 échantillons, deux bandes.
const MAX_SAMPLES: usize = 1 << 17;

/// Contenu du paquet, et mémoire du précédent (reprise de l'XLL).
const PACKET_CORE: u8 = 1;
const PACKET_EXSS: u8 = 2;
const PACKET_XLL: u8 = 4;
const PACKET_RECOVERY: u8 = 8;
const PACKET_RESIDUAL: u8 = 16;
const PACKET_LBR: u8 = 32;

/// Format des échantillons de sortie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DtsFormat {
    Float,
    Int(u8),
}

/// Disposition de sortie, fixée par le premier paquet décodé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DtsLayout {
    pub speakers: SpeakerLayout,
    pub sample_rate: u32,
    pub format: DtsFormat,
    /// Fréquence de la trame Core du paquet (0 sans Core) : une trame Core de n échantillons
    /// en rend n × `sample_rate / core_rate`.
    pub core_rate: u32,
    /// Échantillons d'un paquet sans Core.
    pub packet_samples: u32,
}

impl DtsLayout {
    pub(super) fn channels(&self) -> usize {
        self.speakers.count
    }

    /// Échantillons rendus par un paquet dont la trame Core en annonce `core_samples`.
    pub(super) fn output_samples(&self, core_samples: u32) -> u64 {
        if core_samples == 0 || self.core_rate == 0 {
            u64::from(self.packet_samples)
        } else {
            u64::from(core_samples) * u64::from(self.sample_rate) / u64::from(self.core_rate)
        }
    }
}

/// Haut-parleur de chaque canal principal du Core, dans l'ordre du flux (tableau 5-4).
fn primary_speakers(amode: u8) -> &'static [usize] {
    match amode {
        0 => &[SPEAKER_C],
        1..=4 => &[SPEAKER_L, SPEAKER_R],
        5 => &[SPEAKER_C, SPEAKER_L, SPEAKER_R],
        6 => &[SPEAKER_L, SPEAKER_R, SPEAKER_CS],
        7 => &[SPEAKER_C, SPEAKER_L, SPEAKER_R, SPEAKER_CS],
        8 => &[SPEAKER_L, SPEAKER_R, SPEAKER_LS, SPEAKER_RS],
        _ => &[SPEAKER_C, SPEAKER_L, SPEAKER_R, SPEAKER_LS, SPEAKER_RS],
    }
}

/// Extensions de canaux du Core décodées dans le paquet.
#[derive(Debug, Clone, Copy)]
enum ChannelExtension {
    None,
    Xch,
    Xxch(XxchInfo),
}

pub(super) struct FrameDecoder {
    core: CoreDecoder,
    exss: ExssParser,
    xll: XllDecoder,
    xll_output: XllOutput,
    lbr: Box<LbrDecoder>,
    layout: Option<DtsLayout>,
    /// Paquets décodés sans encore de disposition (attente de l'XLL).
    waited: usize,
    previous: u8,
    /// Canaux du Core (principaux, extensions, puis LFE) par haut-parleur.
    core_planes_float: Vec<Vec<f32>>,
    core_planes_int: Vec<Vec<i32>>,
    core_plane_of: [Option<usize>; SPEAKER_COUNT],
    float_planes: Vec<Vec<f32>>,
    int_planes: Vec<Vec<i32>>,
    samples: usize,
}

impl FrameDecoder {
    pub(super) fn new() -> Self {
        Self {
            core: CoreDecoder::new(),
            exss: ExssParser::default(),
            xll: XllDecoder::new(),
            xll_output: XllOutput::new(),
            lbr: Box::new(LbrDecoder::new()),
            layout: None,
            waited: 0,
            previous: 0,
            core_planes_float: Vec::new(),
            core_planes_int: Vec::new(),
            core_plane_of: [None; SPEAKER_COUNT],
            float_planes: Vec::new(),
            int_planes: Vec::new(),
            samples: 0,
        }
    }

    /// Nouveau départ au début du flux (après la détection de la disposition) : état d'un
    /// décodeur neuf, disposition gardée.
    pub(super) fn restart(&mut self) {
        self.reset();
        self.core.restart();
        self.lbr.restart();
        self.previous = 0;
    }

    /// Oublie l'historique (déplacement) ; la disposition et l'état des champs statiques du
    /// sous-flux d'extension sont gardés. Le paquet suivant est une reprise XLL.
    pub(super) fn reset(&mut self) {
        self.core.reset();
        self.xll.reset();
        self.lbr.flush();
        self.previous &= PACKET_CORE | PACKET_EXSS | PACKET_XLL | PACKET_LBR;
    }

    pub(super) fn layout(&self) -> Option<DtsLayout> {
        self.layout
    }

    pub(super) fn planes(&self) -> AudioPlanes<'_> {
        match self.layout.map(|layout| layout.format) {
            Some(DtsFormat::Int(_)) => AudioPlanes::Int(&self.int_planes),
            _ => AudioPlanes::Float(&self.float_planes),
        }
    }

    #[cfg(test)]
    pub(super) fn samples(&self) -> usize {
        self.samples
    }

    /// Contrôles faits et échecs, par type, depuis la création (mesures).
    #[cfg(test)]
    pub(super) fn crc_counts(&self) -> [[u64; 2]; super::dts_crc::CRC_KINDS] {
        let mut total = [[0; 2]; super::dts_crc::CRC_KINDS];
        for check in [&self.exss.crc, &self.xll.crc, &self.core.crc, &self.lbr.crc] {
            check.add_counts(&mut total);
        }
        total
    }

    /// Paquet masqué : `samples` échantillons de silence dans la disposition du flux (0 si
    /// elle n'est pas encore connue).
    pub(super) fn conceal(&mut self, samples: usize) -> usize {
        let Some(layout) = self.layout else {
            self.samples = 0;
            return 0;
        };
        let samples = samples.min(MAX_SAMPLES);
        self.prepare_output(&layout, samples);
        match layout.format {
            DtsFormat::Float => {
                for plane in &mut self.float_planes {
                    plane[..samples].fill(0.0);
                }
            }
            DtsFormat::Int(_) => {
                for plane in &mut self.int_planes {
                    plane[..samples].fill(0);
                }
            }
        }
        self.samples = samples;
        samples
    }

    /// Retire les `count` premiers échantillons du paquet décodé (reprise après un
    /// déplacement au milieu d'un paquet).
    pub(super) fn shift(&mut self, count: usize) {
        let samples = self.samples;
        let count = count.min(samples);
        for plane in &mut self.float_planes {
            plane.copy_within(count..samples, 0);
        }
        for plane in &mut self.int_planes {
            plane.copy_within(count..samples, 0);
        }
        self.samples = samples - count;
    }

    /// Décode un paquet : trame Core éventuelle suivie d'un sous-flux d'extension, ou sous-flux
    /// seul. Renvoie le nombre d'échantillons rendus (0 si la disposition attend encore la
    /// première trame XLL).
    pub(super) fn decode(&mut self, data: &[u8]) -> io::Result<usize> {
        self.samples = 0;
        let mut packet = 0u8;
        let mut core = None;
        let mut exss_start = 0;
        if data.len() >= 4 && u32::from_be_bytes([data[0], data[1], data[2], data[3]]) == CORE_SYNC
        {
            let mut reader = BitReader::new(data);
            let header = CoreHeader::parse(&mut reader)?;
            let header_bits = reader.position();
            // Trame tronquée (fin de fichier, DTS dans un WAVE) : décodée si ses données
            // suffisent, comme le décodeur de référence.
            let frame = &data[..header.frame_size.min(data.len())];
            let mut reader = BitReader::new(frame);
            reader.skip_bits(header_bits)?;
            self.core.decode_core(&mut reader, &header)?;
            let data_end = reader.position();
            packet |= PACKET_CORE;
            // Le sous-flux suit la trame, aligné sur 4 octets.
            let aligned = header.frame_size.div_ceil(4) * 4;
            if data.len() > aligned + 4 {
                exss_start = aligned;
            }
            core = Some((header, data_end));
        }
        let mut asset = None;
        // Sous-flux présent mais illisible (CRC d'en-tête faux) : Core seul.
        let mut exss_rejected = false;
        if let Some(bytes) = data.get(exss_start..exss_start + 4)
            && u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == EXSS_SYNC
            && (packet & PACKET_CORE != 0 || exss_start == 0)
        {
            match self.exss.parse(&data[exss_start..]) {
                Ok((_, parsed)) => {
                    packet |= PACKET_EXSS;
                    asset = Some(parsed);
                }
                Err(_) => exss_rejected = true,
            }
        }
        let exss = &data[exss_start.min(data.len())..];
        if let Some(asset) = asset
            .as_ref()
            .filter(|asset| asset.extension_mask & EXSS_XLL != 0)
        {
            let component = exss
                .get(asset.xll.offset..asset.xll.offset + asset.xll.size)
                .unwrap_or(&[]);
            match self.xll.parse(component, asset) {
                Ok(XllStatus::Decoded) => packet |= PACKET_XLL,
                // Synchronisation XLL perdue : reprise sur le Core, avec l'état précédent.
                Ok(XllStatus::Waiting)
                    if self.previous & PACKET_XLL != 0 && packet & PACKET_CORE != 0 =>
                {
                    packet |= PACKET_XLL | PACKET_RECOVERY;
                }
                _ => {}
            }
        }
        // Composante LBR : rendue en priorité, comme dans le décodeur de référence.
        if let Some(asset) = asset
            .as_ref()
            .filter(|asset| asset.extension_mask & EXSS_LBR != 0)
            && let Some(component) = exss.get(asset.lbr.offset..)
            && self.lbr.parse(component, asset.lbr.size).is_ok()
        {
            packet |= PACKET_LBR;
            let result = self.output_lbr();
            self.previous = packet;
            return result;
        }
        let xll_asset = asset.is_some_and(|asset| asset.extension_mask & EXSS_XLL != 0);
        // Flux sans perte dont le sous-flux est rejeté : Core en virgule fixe, comme le repli
        // d'une trame XLL illisible.
        let fixed_fallback = exss_rejected
            && self
                .layout
                .is_some_and(|layout| matches!(layout.format, DtsFormat::Int(_)));
        let Some((header, data_end)) = core else {
            if packet & PACKET_XLL == 0 {
                self.previous = packet;
                return Err(unsupported("Paquet DTS-HD sans Core, XLL ni LBR décodable"));
            }
            let result = self.output_xll(None, packet);
            self.previous = packet;
            return result;
        };
        let extension =
            self.decode_extensions(data, exss, &header, data_end, asset.as_ref(), packet)?;
        let result = if packet & PACKET_XLL != 0 {
            let x96 = self.xll.chsets[0].frequency == 96_000 && header.sample_rate == 48_000;
            self.synthesize_core_fixed(&header, &extension, x96, false)?;
            if self.previous & PACKET_RESIDUAL == 0
                && self.xll.residual_chsets > 0
                && self.xll.chset_count > 1
            {
                packet |= PACKET_RECOVERY;
            }
            packet |= PACKET_RESIDUAL;
            match self.output_xll(Some((&header, x96)), packet) {
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    self.output_core_fixed(&header, &extension, x96, true)
                }
                other => other,
            }
        } else if xll_asset || fixed_fallback {
            let x96 = self.core.x96.channels > 0 || self.stream_doubles(&header);
            self.synthesize_core_fixed(&header, &extension, x96, self.core.x96.channels > 0)?;
            packet |= PACKET_RESIDUAL;
            self.output_core_fixed(&header, &extension, x96, true)
        } else {
            self.output_core_float(&header, &extension)
        };
        self.previous = packet;
        result
    }

    /// Extensions de canaux (XXCh du sous-flux ou de la trame, sinon XCh), XBR, puis X96
    /// (sauf avec l'XLL, qui le remplace). Une extension illisible est ignorée.
    fn decode_extensions(
        &mut self,
        data: &[u8],
        exss: &[u8],
        header: &CoreHeader,
        data_end: usize,
        asset: Option<&ExssAsset>,
        packet: u8,
    ) -> io::Result<ChannelExtension> {
        let mask = asset.map_or(0, |asset| asset.extension_mask);
        let frame = &data[..header.frame_size.min(data.len())];
        let primary = self.core.channels();
        let mut core_mask = primary_speakers(header.amode)
            .iter()
            .fold(0, |mask, &speaker| mask | (1u32 << speaker));
        if header.lfe > 0 {
            core_mask |= 1 << SPEAKER_LFE1;
        }
        let first_word = data_end.div_ceil(32);
        let core_extension = |id: u8| header.ext_audio && header.ext_audio_id == id;
        let mut extension = ChannelExtension::None;
        let decoded = if let Some(asset) = asset.filter(|_| mask & EXSS_XXCH != 0) {
            exss.get(asset.xxch.offset..asset.xxch.offset + asset.xxch.size)
                .ok_or_else(|| invalid_data("XXCh hors du sous-flux"))
                .and_then(|component| self.core.decode_xxch(component, 0, header, core_mask, true))
                .map(ChannelExtension::Xxch)
        } else if core_extension(6) {
            match find_core_xxch(data, header.frame_size, first_word) {
                Some(position) => self
                    .core
                    .decode_xxch(data, position, header, core_mask, false)
                    .map(ChannelExtension::Xxch),
                None => Ok(ChannelExtension::None),
            }
        } else if core_extension(0) && !matches!(header.amode, 6 | 7) {
            self.decode_xch(frame, data_end, header)
        } else {
            Ok(ChannelExtension::None)
        };
        match decoded {
            Ok(found) => extension = found,
            Err(_) => self.core.truncate_channels(primary),
        }
        if let Some(asset) = asset.filter(|_| mask & EXSS_XBR != 0)
            && let Some(component) = exss.get(asset.xbr.offset..asset.xbr.offset + asset.xbr.size)
        {
            let _ = self.core.decode_xbr(component, header);
        }
        self.core.x96.channels = 0;
        if packet & PACKET_XLL == 0 {
            let decoded = if let Some(asset) = asset.filter(|_| mask & EXSS_X96 != 0) {
                exss.get(asset.x96.offset..asset.x96.offset + asset.x96.size)
                    .ok_or_else(|| invalid_data("X96 hors du sous-flux"))
                    .and_then(|component| self.core.decode_exss_x96(component, header))
            } else if core_extension(2) {
                match find_core_x96(frame, first_word) {
                    Some(position) => self.core.decode_core_x96(frame, position, header),
                    None => Ok(()),
                }
            } else {
                Ok(())
            };
            if decoded.is_err() {
                self.core.x96.channels = 0;
            }
        }
        Ok(extension)
    }

    /// Cherche l'XCh en partant de la fin de la trame, sur des mots de 32 bits, comme le
    /// recommande la norme (un faux mot de synchronisation est possible plus tôt) : la
    /// distance à la fin de trame doit valoir XChFSIZE + 1 (ou XChFSIZE, flux anciens).
    fn decode_xch(
        &mut self,
        frame: &[u8],
        data_end: usize,
        header: &CoreHeader,
    ) -> io::Result<ChannelExtension> {
        let start = (data_end / 32) * 4;
        let mut position = (frame.len() / 4) * 4;
        while position >= start + 4 {
            position -= 4;
            let word = |at: usize| {
                frame.get(at..at + 4).map_or(0, |bytes| {
                    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                })
            };
            if word(position) != XCH_SYNC {
                continue;
            }
            let next = word(position + 4);
            let size = (next >> 22) as usize + 1;
            let distance = frame.len() - position;
            // AMODE = 1 et PCHS = 0 : un seul canal d'extension.
            if size >= 96
                && (size == distance || size - 1 == distance)
                && (next >> 15) & 0x7F == 0x08
            {
                let mut reader = BitReader::new(frame);
                reader.skip_bits(position * 8 + 49)?;
                self.core.decode_xch(&mut reader, header)?;
                return Ok(ChannelExtension::Xch);
            }
        }
        Ok(ChannelExtension::None)
    }

    /// Haut-parleur de chaque canal décodé du Core (puis le LFE) et masque correspondant.
    fn core_speakers(
        &self,
        header: &CoreHeader,
        extension: &ChannelExtension,
    ) -> io::Result<([usize; MAX_CHANNELS + 1], usize, u32)> {
        let mut speakers = [0usize; MAX_CHANNELS + 1];
        let primary = primary_speakers(header.amode);
        let channels = self.core.channels();
        let mut mask = 0u32;
        for channel in 0..channels {
            let speaker = if channel < primary.len() {
                let speaker = primary[channel];
                match extension {
                    ChannelExtension::Xxch(info) => {
                        if info.core_mask & (1 << speaker) != 0 {
                            speaker
                        } else if speaker == SPEAKER_LS && info.core_mask & (1 << SPEAKER_LSS) != 0
                        {
                            SPEAKER_LSS
                        } else if speaker == SPEAKER_RS && info.core_mask & (1 << SPEAKER_RSS) != 0
                        {
                            SPEAKER_RSS
                        } else {
                            return Err(invalid_data("Canal du Core absent du masque XXCh"));
                        }
                    }
                    _ => speaker,
                }
            } else {
                match extension {
                    ChannelExtension::Xch => SPEAKER_CS,
                    ChannelExtension::Xxch(info) => {
                        let rank = channel - primary.len();
                        (SPEAKER_CS..32)
                            .filter(|&speaker| info.speaker_mask & (1 << speaker) != 0)
                            .nth(rank)
                            .ok_or_else(|| invalid_data("Canal XXCh sans haut-parleur"))?
                    }
                    ChannelExtension::None => {
                        return Err(invalid_data("Canal DTS sans haut-parleur"));
                    }
                }
            };
            speakers[channel] = speaker;
            mask |= 1 << speaker;
        }
        let mut count = channels;
        if header.lfe > 0 {
            speakers[count] = SPEAKER_LFE1;
            mask |= 1 << SPEAKER_LFE1;
            count += 1;
        }
        Ok((speakers, count, mask))
    }

    /// Plans de travail du Core, un par canal décodé (LFE en dernier).
    fn prepare_core_planes(&mut self, speakers: &[usize], samples: usize, integer: bool) {
        self.core_plane_of = [None; SPEAKER_COUNT];
        for (index, &speaker) in speakers.iter().enumerate() {
            self.core_plane_of[speaker] = Some(index);
        }
        let count = speakers.len();
        if integer {
            self.core_planes_int
                .resize_with(count.max(self.core_planes_int.len()), Vec::new);
            for plane in &mut self.core_planes_int[..count] {
                plane.resize(samples.max(plane.len()), 0);
            }
        } else {
            self.core_planes_float
                .resize_with(count.max(self.core_planes_float.len()), Vec::new);
            for plane in &mut self.core_planes_float[..count] {
                plane.resize(samples.max(plane.len()), 0.0);
            }
        }
    }

    /// Synthèse entière du Core (base de l'XLL ou repli en virgule fixe).
    fn synthesize_core_fixed(
        &mut self,
        header: &CoreHeader,
        extension: &ChannelExtension,
        x96: bool,
        x96_data: bool,
    ) -> io::Result<()> {
        let (speakers, count, _) = self.core_speakers(header, extension)?;
        let samples = header.samples() << usize::from(x96);
        self.prepare_core_planes(&speakers[..count], samples, true);
        let channels = self.core.channels();
        let lfe = (header.lfe > 0).then_some(channels);
        self.core.synthesize_fixed(
            header,
            &mut self.core_planes_int,
            &IDENTITY[..channels],
            lfe,
            x96,
            x96_data,
        )
    }

    fn output_xll(&mut self, core: Option<(&CoreHeader, bool)>, packet: u8) -> io::Result<usize> {
        let core_output = core.map(|(header, x96)| {
            let mut mask = 0;
            for (speaker, plane) in self.core_plane_of.iter().enumerate() {
                if plane.is_some() {
                    mask |= 1 << speaker;
                }
            }
            CoreOutput {
                mask,
                planes: &self.core_planes_int,
                plane_of: &self.core_plane_of,
                sample_rate: header.sample_rate << u32::from(x96),
                samples: header.samples() << usize::from(x96),
            }
        });
        self.xll.filter(
            core_output.as_ref(),
            packet & PACKET_RECOVERY != 0,
            &mut self.xll_output,
        )?;
        let output = &self.xll_output;
        let bits = if output.storage_bits > 16 { 24 } else { 16 };
        let layout = DtsLayout {
            speakers: SpeakerLayout::from_mask(output.mask),
            sample_rate: output.sample_rate,
            format: DtsFormat::Int(bits),
            core_rate: core.map_or(0, |(header, _)| header.sample_rate),
            packet_samples: output.samples as u32,
        };
        let samples = output.samples.min(MAX_SAMPLES);
        let shift = output.shift;
        if !self.establish(layout, true, true) {
            return Ok(0);
        }
        let (low, high) = if bits == 16 {
            (i32::from(i16::MIN), i32::from(i16::MAX))
        } else {
            (-(1 << 23), (1 << 23) - 1)
        };
        let stream = self.layout.unwrap_or(layout);
        self.prepare_output(&stream, samples);
        for (plane, &speaker) in stream.speakers.speakers().iter().enumerate() {
            let source = self.xll_output.speaker(&self.xll, usize::from(speaker));
            write_int(
                &mut self.int_planes,
                &mut self.float_planes,
                plane,
                stream.format,
                source,
                samples,
                |value| (value.wrapping_shl(shift)).clamp(low, high),
                bits,
            );
        }
        self.samples = samples;
        Ok(samples)
    }

    /// Sortie entière du Core synthétisé en virgule fixe : mixages incorporés retirés.
    fn output_core_fixed(
        &mut self,
        header: &CoreHeader,
        extension: &ChannelExtension,
        x96: bool,
        xll_expected: bool,
    ) -> io::Result<usize> {
        let samples = header.samples() << usize::from(x96);
        let core_speakers = self.core_speakers(header, extension)?;
        let plane_of = self.core_plane_of;
        let planes = &mut self.core_planes_int;
        let plane = |speaker: usize| plane_of[speaker];
        match extension {
            ChannelExtension::Xch if header.pcm_resolution & 1 == 1 && header.amode >= 8 => {
                if let (Some(center), Some(left), Some(right)) =
                    (plane(SPEAKER_CS), plane(SPEAKER_LS), plane(SPEAKER_RS))
                {
                    for n in 0..samples {
                        let back = mul(planes[center][n], 5_931_520, 23);
                        planes[left][n] = planes[left][n].wrapping_sub(back);
                        planes[right][n] = planes[right][n].wrapping_sub(back);
                    }
                }
            }
            ChannelExtension::Xxch(info) if info.downmix_embedded => {
                for speaker in 0..info.mask_bits as usize {
                    if info.core_mask & (1 << speaker) != 0
                        && let Some(index) = plane(speaker)
                    {
                        for value in &mut planes[index][..samples] {
                            *value = mul(*value, info.scale_inverse, 16);
                        }
                    }
                }
                let (speakers, _, _) = core_speakers;
                let base = primary_speakers(header.amode).len();
                for channel in 0..info.channels {
                    let Some(source) = plane(speakers[base + channel]) else {
                        continue;
                    };
                    let mut count = 0;
                    for speaker in 0..info.mask_bits as usize {
                        if info.targets[channel] & (1 << speaker) == 0 {
                            continue;
                        }
                        let coefficient =
                            mul(info.coefficients[channel][count], info.scale_inverse, 16);
                        count += 1;
                        if coefficient == 0 {
                            continue;
                        }
                        if let Some(target) = plane(speaker)
                            && target != source
                        {
                            let (to, from) = pair(planes, target, source);
                            for (value, &sample) in to[..samples].iter_mut().zip(&from[..samples]) {
                                *value = value.wrapping_sub(mul(sample, coefficient, 15));
                            }
                        }
                    }
                }
            }
            ChannelExtension::None => {
                for (left, right) in sum_difference_pairs(header) {
                    if let (Some(left), Some(right)) = (plane(left), plane(right)) {
                        let (a, b) = pair(planes, left, right);
                        for (l, r) in a[..samples].iter_mut().zip(&mut b[..samples]) {
                            let (sum, difference) = (l.wrapping_add(*r), l.wrapping_sub(*r));
                            *l = sum;
                            *r = difference;
                        }
                    }
                }
            }
            _ => {}
        }
        let mask = core_speakers.2;
        let layout = DtsLayout {
            speakers: SpeakerLayout::from_mask(mask),
            sample_rate: header.sample_rate << u32::from(x96),
            format: DtsFormat::Int(24),
            core_rate: header.sample_rate,
            packet_samples: samples as u32,
        };
        if !self.establish(layout, false, xll_expected) {
            return Ok(0);
        }
        let stream = self.layout.unwrap_or(layout);
        self.prepare_output(&stream, samples);
        let shift = match stream.format {
            DtsFormat::Int(16) => 8,
            _ => 0,
        };
        for (plane, &speaker) in stream.speakers.speakers().iter().enumerate() {
            let source = self.core_plane_of[usize::from(speaker)]
                .map(|index| &self.core_planes_int[index][..samples]);
            write_int(
                &mut self.int_planes,
                &mut self.float_planes,
                plane,
                stream.format,
                source,
                samples,
                |value| value.clamp(-(1 << 23), (1 << 23) - 1) >> shift,
                24,
            );
        }
        self.samples = samples;
        Ok(samples)
    }

    /// Sortie flottante du Core et de ses extensions avec perte.
    fn output_core_float(
        &mut self,
        header: &CoreHeader,
        extension: &ChannelExtension,
    ) -> io::Result<usize> {
        let (speakers, count, mask) = self.core_speakers(header, extension)?;
        let x96 = self.core.x96.channels > 0 || self.stream_doubles(header);
        let samples = header.samples() << usize::from(x96);
        if x96 {
            // Banc flottant à 64 bandes, LFE suréchantillonné.
            self.prepare_core_planes(&speakers[..count], samples, false);
            let channels = self.core.channels();
            self.core
                .synthesize_x96(header, &mut self.core_planes_float, &IDENTITY[..channels]);
            if header.lfe > 0 {
                self.core
                    .synthesize_lfe_x96(header, &mut self.core_planes_float[channels]);
            }
        } else {
            self.prepare_core_planes(&speakers[..count], samples, false);
            let channels = self.core.channels();
            let lfe = (header.lfe > 0).then_some(channels);
            self.core.synthesize(
                header,
                &mut self.core_planes_float,
                &IDENTITY[..channels],
                lfe,
            );
        }
        let plane_of = self.core_plane_of;
        let plane = |speaker: usize| plane_of[speaker];
        let planes = &mut self.core_planes_float;
        match extension {
            ChannelExtension::Xch if header.pcm_resolution & 1 == 1 && header.amode >= 8 => {
                if let Some(center) = plane(SPEAKER_CS) {
                    for side in [SPEAKER_LS, SPEAKER_RS] {
                        if let Some(side) = plane(side) {
                            let (target, source) = pair(planes, side, center);
                            for (value, &back) in
                                target[..samples].iter_mut().zip(&source[..samples])
                            {
                                *value -= back * std::f32::consts::FRAC_1_SQRT_2;
                            }
                        }
                    }
                }
            }
            ChannelExtension::Xxch(info) if info.downmix_embedded => {
                let base = primary_speakers(header.amode).len();
                for channel in 0..info.channels {
                    let Some(source) = plane(speakers[base + channel]) else {
                        continue;
                    };
                    let mut rank = 0;
                    for speaker in 0..info.mask_bits as usize {
                        if info.targets[channel] & (1 << speaker) == 0 {
                            continue;
                        }
                        let coefficient = info.coefficients[channel][rank];
                        rank += 1;
                        if coefficient == 0 {
                            continue;
                        }
                        if let Some(target) = plane(speaker)
                            && target != source
                        {
                            let factor = coefficient as f32 * (-1.0 / 32_768.0);
                            let (to, from) = pair(planes, target, source);
                            for (value, &sample) in to[..samples].iter_mut().zip(&from[..samples]) {
                                *value += sample * factor;
                            }
                        }
                    }
                }
                let scale = info.scale_inverse as f32 * (1.0 / 65_536.0);
                for speaker in 0..info.mask_bits as usize {
                    if info.core_mask & (1 << speaker) != 0
                        && let Some(index) = plane(speaker)
                    {
                        for value in &mut planes[index][..samples] {
                            *value *= scale;
                        }
                    }
                }
            }
            ChannelExtension::None => {
                for (left, right) in sum_difference_pairs(header) {
                    if let (Some(left), Some(right)) = (plane(left), plane(right)) {
                        let (a, b) = pair(planes, left, right);
                        for (l, r) in a[..samples].iter_mut().zip(&mut b[..samples]) {
                            let (sum, difference) = (*l + *r, *l - *r);
                            *l = sum;
                            *r = difference;
                        }
                    }
                }
            }
            _ => {}
        }
        let layout = DtsLayout {
            speakers: SpeakerLayout::from_mask(mask),
            sample_rate: header.sample_rate << u32::from(x96),
            format: DtsFormat::Float,
            core_rate: header.sample_rate,
            packet_samples: samples as u32,
        };
        Ok(self.emit_float(layout, samples))
    }

    /// Sortie flottante de la composante LBR analysée.
    fn output_lbr(&mut self) -> io::Result<usize> {
        let samples = self.lbr.frame_samples();
        let (speakers, count) = self.lbr.speakers();
        self.prepare_core_planes(&speakers[..count], samples, false);
        self.lbr.filter(&mut self.core_planes_float);
        let mask = speakers[..count]
            .iter()
            .fold(0, |mask, &speaker| mask | (1u32 << speaker));
        let layout = DtsLayout {
            speakers: SpeakerLayout::from_mask(mask),
            sample_rate: self.lbr.sample_rate,
            format: DtsFormat::Float,
            core_rate: 0,
            packet_samples: samples as u32,
        };
        Ok(self.emit_float(layout, samples))
    }

    /// Rend les plans flottants de travail (`core_planes_float`, par haut-parleur) dans la
    /// disposition du flux, fixée au besoin par ce paquet.
    fn emit_float(&mut self, layout: DtsLayout, samples: usize) -> usize {
        self.establish(layout, false, false);
        let stream = self.layout.unwrap_or(layout);
        self.prepare_output(&stream, samples);
        for (plane, &speaker) in stream.speakers.speakers().iter().enumerate() {
            let source = self.core_plane_of[usize::from(speaker)]
                .map(|index| &self.core_planes_float[index][..samples]);
            match stream.format {
                DtsFormat::Float => {
                    let target = &mut self.float_planes[plane][..samples];
                    match source {
                        Some(source) => target.copy_from_slice(source),
                        None => target.fill(0.0),
                    }
                }
                DtsFormat::Int(bits) => {
                    let limit = (1i32 << (bits - 1)) as f32;
                    let scale = limit;
                    let target = &mut self.int_planes[plane][..samples];
                    match source {
                        Some(source) => {
                            for (value, &sample) in target.iter_mut().zip(source) {
                                *value = (sample * scale).round().clamp(-limit, limit - 1.0) as i32;
                            }
                        }
                        None => target.fill(0),
                    }
                }
            }
        }
        self.samples = samples;
        samples
    }

    /// Flux rendu au double de la fréquence du Core (X96 ou XLL à 96 kHz) : un paquet sans
    /// données X96 ni XLL passe quand même par le banc à 64 bandes, sans bandes hautes.
    fn stream_doubles(&self, header: &CoreHeader) -> bool {
        self.layout.is_some_and(|layout| {
            layout.core_rate == header.sample_rate && layout.sample_rate == 2 * header.sample_rate
        })
    }

    /// Fixe la disposition du flux au premier paquet utilisable ; un paquet de repli (Core
    /// en attendant l'XLL annoncé) ne la fixe qu'après `XLL_WAIT` paquets. Faux : paquet non
    /// rendu.
    fn establish(&mut self, layout: DtsLayout, final_layout: bool, xll_expected: bool) -> bool {
        if self.layout.is_some() {
            return true;
        }
        if final_layout || !xll_expected || self.waited >= XLL_WAIT {
            self.layout = Some(layout);
            return true;
        }
        self.waited += 1;
        false
    }

    fn prepare_output(&mut self, layout: &DtsLayout, samples: usize) {
        let channels = layout.channels();
        match layout.format {
            DtsFormat::Float => {
                self.float_planes.resize_with(channels, Vec::new);
                for plane in &mut self.float_planes {
                    plane.resize(samples.max(MAX_BLOCKS * 32).max(plane.len()), 0.0);
                }
            }
            DtsFormat::Int(_) => {
                self.int_planes.resize_with(channels, Vec::new);
                for plane in &mut self.int_planes {
                    plane.resize(samples.max(MAX_BLOCKS * 32).max(plane.len()), 0);
                }
            }
        }
    }
}

/// Paires somme/différence (tableaux 5-18 et 5-19), sans extension de canaux.
fn sum_difference_pairs(header: &CoreHeader) -> impl Iterator<Item = (usize, usize)> {
    let front = (header.sum_difference_front && header.amode > 0) || header.amode == 3;
    let surround = header.sum_difference_surround && header.amode >= 8;
    [
        (front, SPEAKER_L, SPEAKER_R),
        (surround, SPEAKER_LS, SPEAKER_RS),
    ]
    .into_iter()
    .filter(|&(enabled, _, _)| enabled)
    .map(|(_, left, right)| (left, right))
}

/// Copie entière d'un haut-parleur dans le plan de sortie, convertie si le flux est rendu en
/// flottant (échantillons du paquet de `bits` bits).
#[allow(clippy::too_many_arguments)]
fn write_int(
    int_planes: &mut [Vec<i32>],
    float_planes: &mut [Vec<f32>],
    plane: usize,
    format: DtsFormat,
    source: Option<&[i32]>,
    samples: usize,
    convert: impl Fn(i32) -> i32,
    bits: u8,
) {
    match format {
        DtsFormat::Int(_) => {
            let target = &mut int_planes[plane][..samples];
            match source {
                Some(source) => {
                    for (value, &sample) in target.iter_mut().zip(source) {
                        *value = convert(sample);
                    }
                }
                None => target.fill(0),
            }
        }
        DtsFormat::Float => {
            let scale = 1.0 / (1u32 << (bits - 1)) as f32;
            let target = &mut float_planes[plane][..samples];
            match source {
                Some(source) => {
                    for (value, &sample) in target.iter_mut().zip(source) {
                        *value = convert(sample) as f32 * scale;
                    }
                }
                None => target.fill(0.0),
            }
        }
    }
}

/// `a·b / 2^bits` arrondi au plus proche, tronqué à 32 bits.
#[inline(always)]
fn mul(a: i32, b: i32, bits: u32) -> i32 {
    ((i64::from(a) * i64::from(b) + (1 << (bits - 1))) >> bits) as i32
}

/// Deux plans distincts empruntés en même temps.
fn pair<T>(planes: &mut [Vec<T>], first: usize, second: usize) -> (&mut Vec<T>, &mut Vec<T>) {
    if first < second {
        let (low, high) = planes.split_at_mut(second);
        (&mut low[first], &mut high[0])
    } else {
        let (low, high) = planes.split_at_mut(first);
        (&mut high[0], &mut low[second])
    }
}

#[cfg(test)]
#[path = "dts_frame_tests.rs"]
mod tests;
