//! En-tête d'un ensemble de canaux XLL (ETSI TS 102 114, 8.3.2) et ses tampons. Comme le
//! décodeur de référence : tous les ensembles d'une trame partagent fréquence, nombre de
//! bandes et résolutions ; sans correspondance canal → haut-parleur directe, seul un couple
//! Lt/Rt ou Lh/Rh (un ensemble de deux canaux) est accepté ; fréquences jusqu'à 192 kHz, sans
//! modificateur ni ensemble de remplacement.

use super::dts_exss::reader_at;
use super::dts_speakers::{MASK_STEREO, SPEAKER_L, SPEAKER_R};
use super::dts_xll_tables::{DMIX_TABLE, INV_DMIX_TABLE, REFLECTION};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(super) const MAX_CHANNELS: usize = 16;
pub(super) const MAX_ORDER: usize = 16;
/// Échantillons d'historique du banc de recombinaison, rangés avant la bande 0.
pub(super) const HISTORY: usize = 8;
/// Fréquences des ensembles (tableau 8-5).
const FREQUENCIES: [u32; 16] = [
    8_000, 16_000, 32_000, 64_000, 128_000, 22_050, 44_100, 88_200, 176_400, 352_800, 12_000,
    24_000, 48_000, 96_000, 192_000, 384_000,
];
/// Canaux de sortie des mixages primaires (tableau 8-8), types 0 à 6.
const PRIMARY_DOWNMIX_CHANNELS: [usize; 7] = [1, 2, 2, 3, 3, 4, 4];

/// Paramètres et échantillons d'une bande de fréquence d'un ensemble.
pub(super) struct XllBand {
    pub decorrelation: bool,
    pub original_order: [u8; MAX_CHANNELS],
    pub decorrelation_coefficients: [i32; MAX_CHANNELS / 2],
    pub adaptive_order: [u8; MAX_CHANNELS],
    pub highest_order: usize,
    pub fixed_order: [u8; MAX_CHANNELS],
    /// Coefficients de réflexion Q16.
    pub reflection: [[i32; MAX_ORDER]; MAX_CHANNELS],
    pub downmix_embedded: bool,
    /// Octets de la partie LSB de chaque segment (CRC compris).
    pub lsb_section_size: usize,
    pub scalable_lsbs: [u8; MAX_CHANNELS],
    pub bit_width_adjust: [u8; MAX_CHANNELS],
    /// Parties MSB, précédées de `HISTORY` échantillons, puis LSB, par canal.
    pub msb: Vec<Vec<i32>>,
    pub lsb: Vec<Vec<i32>>,
}

impl XllBand {
    fn new() -> Self {
        Self {
            decorrelation: false,
            original_order: [0; MAX_CHANNELS],
            decorrelation_coefficients: [0; MAX_CHANNELS / 2],
            adaptive_order: [0; MAX_CHANNELS],
            highest_order: 0,
            fixed_order: [0; MAX_CHANNELS],
            reflection: [[0; MAX_ORDER]; MAX_CHANNELS],
            downmix_embedded: false,
            lsb_section_size: 0,
            scalable_lsbs: [0; MAX_CHANNELS],
            bit_width_adjust: [0; MAX_CHANNELS],
            msb: Vec::new(),
            lsb: Vec::new(),
        }
    }
}

/// Paramètres de codage d'un segment, repris d'un segment à l'autre sur demande.
#[derive(Clone, Copy)]
pub(super) struct SegmentCoding {
    pub common: bool,
    pub rice: [bool; MAX_CHANNELS],
    pub hybrid_bits: [u32; MAX_CHANNELS],
    pub bits_a: [u32; MAX_CHANNELS],
    pub bits_b: [u32; MAX_CHANNELS],
    pub samples_a: [usize; MAX_CHANNELS],
}

impl Default for SegmentCoding {
    fn default() -> Self {
        Self {
            common: false,
            rice: [false; MAX_CHANNELS],
            hybrid_bits: [0; MAX_CHANNELS],
            bits_a: [0; MAX_CHANNELS],
            bits_b: [0; MAX_CHANNELS],
            samples_a: [0; MAX_CHANNELS],
        }
    }
}

pub(super) struct XllChannelSet {
    pub channels: usize,
    /// Bit k : le canal k porte le signal d'origine (et non un résidu du Core).
    pub residual_encode: u32,
    pub pcm_bits: u32,
    pub storage_bits: u32,
    /// Fréquence de la bande 0.
    pub frequency: u32,
    pub primary: bool,
    pub downmix_embedded: bool,
    pub hierarchical: bool,
    /// Canaux des ensembles hiérarchiques précédents.
    pub hierarchy_offset: usize,
    /// Coefficients Q15 `[canal cible][canal de l'ensemble]`, échelles Q15 et inverses Q16.
    pub downmix: Vec<i32>,
    pub downmix_scale: Vec<i32>,
    pub downmix_scale_inverse: Vec<i32>,
    pub mask: u32,
    /// Haut-parleur de chaque canal.
    pub remap: [u8; MAX_CHANNELS],
    pub band_count: usize,
    pub abits_bits: u32,
    pub bands: [XllBand; 2],
    pub coding: SegmentCoding,
    /// Historique transmis du banc de recombinaison (bande 1), index 1 à 7.
    pub decimator_history: [[i32; HISTORY]; MAX_CHANNELS],
}

impl XllChannelSet {
    pub(super) fn new() -> Self {
        Self {
            channels: 0,
            residual_encode: 0,
            pcm_bits: 0,
            storage_bits: 0,
            frequency: 0,
            primary: false,
            downmix_embedded: false,
            hierarchical: false,
            hierarchy_offset: 0,
            downmix: Vec::new(),
            downmix_scale: Vec::new(),
            downmix_scale_inverse: Vec::new(),
            mask: 0,
            remap: [0; MAX_CHANNELS],
            band_count: 1,
            abits_bits: 0,
            bands: [XllBand::new(), XllBand::new()],
            coding: SegmentCoding::default(),
            decimator_history: [[0; HISTORY]; MAX_CHANNELS],
        }
    }

    /// Tous les canaux sont codés sans référence au Core.
    pub(super) fn is_standalone(&self) -> bool {
        self.residual_encode == (1u32 << self.channels) - 1
    }

    /// Ensemble non primaire dont le mixage vers les ensembles précédents est à défaire.
    pub(super) fn is_hierarchical_downmix(&self) -> bool {
        !self.primary && self.downmix_embedded && self.hierarchical
    }

    /// Largeur de la partie LSB du canal (8.6.1).
    pub(super) fn lsb_width(&self, fixed_lsb_width: u32, band: usize, channel: usize) -> u32 {
        let band = &self.bands[band];
        let adjust = u32::from(band.bit_width_adjust[channel]);
        let width = u32::from(band.scalable_lsbs[channel]);
        if fixed_lsb_width > 0 {
            fixed_lsb_width
        } else if width > 0 && adjust > 0 {
            width + adjust - 1
        } else {
            width + adjust
        }
    }

    /// Lit l'en-tête qui commence au bit `start` de `data`. `first` est l'en-tête de
    /// l'ensemble 0 (sauf pour lui-même).
    pub(super) fn parse_header(
        &mut self,
        data: &[u8],
        start: usize,
        first: Option<&XllChannelSet>,
        context: &HeaderContext,
    ) -> io::Result<usize> {
        let mut reader = reader_at(data, start)?;
        let header_size = reader.read_bits(10)? as usize + 1;
        self.channels = reader.read_bits(4)? as usize + 1;
        self.residual_encode = reader.read_bits(self.channels as u32)?;
        self.pcm_bits = reader.read_bits(5)? + 1;
        self.storage_bits = reader.read_bits(5)? + 1;
        if !matches!(self.storage_bits, 16 | 20 | 24) {
            return Err(unsupported(
                "Résolution de stockage XLL non prise en charge",
            ));
        }
        if self.pcm_bits > self.storage_bits {
            return Err(invalid_data("Résolution XLL invalide"));
        }
        let mut frequency = FREQUENCIES[reader.read_bits(4)? as usize];
        if frequency > 192_000 {
            return Err(unsupported("Fréquence XLL au-delà de 192 kHz"));
        }
        if reader.read_bits(2)? != 0 {
            return Err(unsupported("Modificateur de fréquence XLL"));
        }
        if reader.read_bits(2)? != 0 {
            return Err(unsupported("Ensemble de remplacement XLL"));
        }
        if context.one_to_one {
            self.primary = reader.read_bit()?;
            if self.primary != first.is_none() {
                return Err(invalid_data("Ensemble primaire XLL invalide"));
            }
            let coefficients = reader.read_bit()?;
            self.downmix_embedded = coefficients && reader.read_bit()?;
            let mut downmix_type = 0;
            if coefficients && self.primary {
                downmix_type = reader.read_bits(3)? as usize;
                if downmix_type >= PRIMARY_DOWNMIX_CHANNELS.len() {
                    return Err(invalid_data("Type de mixage XLL invalide"));
                }
            }
            self.hierarchical = reader.read_bit()?;
            if !self.hierarchical && context.chset_count != 1 {
                return Err(unsupported("Ensemble XLL hors hiérarchie"));
            }
            if coefficients {
                let targets = if self.primary {
                    PRIMARY_DOWNMIX_CHANNELS[downmix_type]
                } else {
                    self.hierarchy_offset
                };
                self.parse_downmix(&mut reader, targets)?;
            }
            if !reader.read_bit()? {
                return Err(unsupported("Disposition XLL hors masque de haut-parleurs"));
            }
            self.mask = reader.read_bits(context.mask_bits)?;
            if self.mask.count_ones() as usize != self.channels {
                return Err(invalid_data("Masque de canaux XLL invalide"));
            }
            let mut channel = 0;
            for speaker in 0..context.mask_bits {
                if self.mask & (1 << speaker) != 0 {
                    self.remap[channel] = speaker as u8;
                    channel += 1;
                }
            }
        } else {
            // Lt/Rt ou Lh/Rh : deux canaux sans coefficients de correspondance.
            if self.channels != 2 || context.chset_count != 1 || reader.read_bit()? {
                return Err(unsupported("Correspondance XLL canal → haut-parleur"));
            }
            self.primary = true;
            self.downmix_embedded = false;
            self.hierarchical = false;
            self.mask = MASK_STEREO;
            self.remap[0] = SPEAKER_L as u8;
            self.remap[1] = SPEAKER_R as u8;
        }
        self.band_count = 1;
        if frequency > 96_000 {
            if reader.read_bit()? {
                return Err(unsupported("Bandes de fréquence XLL supplémentaires"));
            }
            self.band_count = 2;
        }
        frequency >>= self.band_count - 1;
        self.frequency = frequency;
        if let Some(first) = first
            && (self.band_count != first.band_count
                || self.frequency != first.frequency
                || self.pcm_bits != first.pcm_bits
                || self.storage_bits != first.storage_bits)
        {
            return Err(unsupported("Ensembles XLL de caractéristiques différentes"));
        }
        self.abits_bits = match self.storage_bits {
            17.. => 5,
            9..=16 => 4,
            _ => 3,
        };
        if (context.chset_count > 1 || self.band_count > 1) && self.abits_bits < 5 {
            self.abits_bits += 1;
        }
        for band in 0..self.band_count {
            self.parse_band_header(&mut reader, band, context)?;
        }
        if reader.position() > header_size * 8 {
            return Err(invalid_data("En-tête d'ensemble XLL tronqué"));
        }
        Ok(header_size * 8)
    }

    /// Coefficients de mixage (C.9) : pour chaque canal cible, l'échelle (ensembles non
    /// primaires) puis un coefficient par canal de l'ensemble ; codes de 9 bits signe + index.
    fn parse_downmix(&mut self, reader: &mut BitReader, targets: usize) -> io::Result<()> {
        let channels = self.channels;
        self.downmix.clear();
        self.downmix_scale.clear();
        self.downmix_scale_inverse.clear();
        for _ in 0..targets {
            // Inverse de l'échelle (sans signe) : les coefficients des ensembles non primaires
            // sont rendus à l'échelle d'origine (UndoDmixScale, C.9).
            let (mut scale, mut inverse) = (0, 0);
            if !self.primary {
                let code = reader.read_bits(9)?;
                let negative = code & 0x100 == 0;
                let index = (code & 0xFF) as usize;
                if index > 0 {
                    let entry = index - 1;
                    if !(40..DMIX_TABLE.len()).contains(&entry) {
                        return Err(invalid_data("Échelle de mixage XLL invalide"));
                    }
                    scale = DMIX_TABLE[entry];
                    inverse = INV_DMIX_TABLE[entry - 40];
                }
                self.downmix_scale
                    .push(if negative { -scale } else { scale });
                self.downmix_scale_inverse
                    .push(if negative { -inverse } else { inverse });
            }
            for _ in 0..channels {
                let code = reader.read_bits(9)?;
                let index = (code & 0xFF) as usize;
                let mut coefficient = if index > 0 {
                    *DMIX_TABLE
                        .get(index - 1)
                        .ok_or_else(|| invalid_data("Coefficient de mixage XLL invalide"))?
                } else {
                    0
                };
                if !self.primary {
                    coefficient = super::dts_xll::mul(inverse, coefficient, 16);
                }
                self.downmix.push(if code & 0x100 == 0 {
                    -coefficient
                } else {
                    coefficient
                });
            }
        }
        Ok(())
    }

    fn parse_band_header(
        &mut self,
        reader: &mut BitReader,
        band_index: usize,
        context: &HeaderContext,
    ) -> io::Result<()> {
        let channels = self.channels;
        let downmix_embedded = self.downmix_embedded;
        let band = &mut self.bands[band_index];
        band.decorrelation = reader.read_bit()?;
        if band.decorrelation && channels > 1 {
            let bits = (channels - 1).ilog2() + 1;
            let mut seen = 0u32;
            for order in &mut band.original_order[..channels] {
                *order = reader.read_bits(bits)? as u8;
                // Une permutation des canaux (le décodeur de référence ne le vérifie pas).
                if usize::from(*order) >= channels || seen & (1 << *order) != 0 {
                    return Err(invalid_data("Ordre des canaux XLL invalide"));
                }
                seen |= 1 << *order;
            }
            for coefficient in &mut band.decorrelation_coefficients[..channels / 2] {
                *coefficient = if reader.read_bit()? {
                    read_linear(reader, 7)?
                } else {
                    0
                };
            }
        } else {
            for (index, order) in band.original_order[..channels].iter_mut().enumerate() {
                *order = index as u8;
            }
            band.decorrelation_coefficients = [0; MAX_CHANNELS / 2];
        }
        band.highest_order = 0;
        for order in &mut band.adaptive_order[..channels] {
            *order = reader.read_bits(4)? as u8;
            band.highest_order = band.highest_order.max(usize::from(*order));
        }
        if band.highest_order > context.segment_samples {
            return Err(invalid_data("Ordre de prédiction XLL invalide"));
        }
        for channel in 0..channels {
            band.fixed_order[channel] = if band.adaptive_order[channel] > 0 {
                0
            } else {
                reader.read_bits(2)? as u8
            };
        }
        for channel in 0..channels {
            for coefficient in 0..usize::from(band.adaptive_order[channel]) {
                let index = read_linear(reader, 8)?;
                if index == -128 {
                    return Err(invalid_data("Coefficient de réflexion XLL invalide"));
                }
                let value = REFLECTION[index.unsigned_abs() as usize];
                band.reflection[channel][coefficient] = if index < 0 { -value } else { value };
            }
        }
        band.downmix_embedded = downmix_embedded && (band_index == 0 || reader.read_bit()?);
        if (band_index == 0 && context.scalable_lsbs) || (band_index > 0 && reader.read_bit()?) {
            band.lsb_section_size = reader.read_bits(context.segment_size_bits)? as usize;
            if band.lsb_section_size > context.frame_size {
                return Err(invalid_data("Partie LSB XLL invalide"));
            }
            if band.lsb_section_size > 0
                && (context.band_crc > 2 || (band_index == 0 && context.band_crc > 1))
            {
                band.lsb_section_size += 2;
            }
            for width in &mut band.scalable_lsbs[..channels] {
                *width = reader.read_bits(4)? as u8;
                if *width > 0 && band.lsb_section_size == 0 {
                    return Err(invalid_data("Partie LSB XLL absente"));
                }
            }
        } else {
            band.lsb_section_size = 0;
            band.scalable_lsbs = [0; MAX_CHANNELS];
        }
        if (band_index == 0 && context.scalable_lsbs) || (band_index > 0 && reader.read_bit()?) {
            for adjust in &mut band.bit_width_adjust[..channels] {
                *adjust = reader.read_bits(4)? as u8;
            }
        } else {
            band.bit_width_adjust = [0; MAX_CHANNELS];
        }
        Ok(())
    }

    /// Tampons des bandes pour `samples` échantillons par canal ; aucune allocation tant que
    /// la taille ne change pas.
    pub(super) fn prepare_buffers(&mut self, samples: usize) {
        let channels = self.channels;
        for band in &mut self.bands[..self.band_count] {
            band.msb.resize_with(channels.max(band.msb.len()), Vec::new);
            for plane in &mut band.msb[..channels] {
                plane.resize(HISTORY + samples, 0);
            }
            if band.lsb_section_size > 0 {
                band.lsb.resize_with(channels.max(band.lsb.len()), Vec::new);
                for plane in &mut band.lsb[..channels] {
                    plane.resize(samples, 0);
                }
            }
        }
    }

    /// Efface une bande (tout le segment `segment`, ou toute la trame).
    pub(super) fn clear_band(
        &mut self,
        band: usize,
        segment: Option<usize>,
        segment_samples: usize,
    ) {
        let frame_samples = self.bands[0]
            .msb
            .first()
            .map_or(0, |plane| plane.len() - HISTORY);
        let (offset, count) = match segment {
            Some(segment) => (segment * segment_samples, segment_samples),
            None => (0, frame_samples),
        };
        let channels = self.channels;
        let target = &mut self.bands[band];
        for plane in &mut target.msb[..channels] {
            if let Some(range) = plane.get_mut(HISTORY + offset..HISTORY + offset + count) {
                range.fill(0);
            }
        }
        if target.lsb_section_size > 0 {
            for plane in &mut target.lsb[..channels] {
                if let Some(range) = plane.get_mut(offset..offset + count) {
                    range.fill(0);
                }
            }
        }
        if band > 0 && segment.is_none_or(|segment| segment == 0) {
            self.decimator_history = [[0; HISTORY]; MAX_CHANNELS];
        }
        if segment.is_none() {
            target.scalable_lsbs = [0; MAX_CHANNELS];
            target.bit_width_adjust = [0; MAX_CHANNELS];
        }
    }
}

/// Champs de l'en-tête commun utiles aux en-têtes d'ensembles.
pub(super) struct HeaderContext {
    pub one_to_one: bool,
    pub chset_count: usize,
    pub mask_bits: u32,
    pub segment_samples: usize,
    pub segment_size_bits: u32,
    pub band_crc: u32,
    pub scalable_lsbs: bool,
    pub frame_size: usize,
}

/// Entier signé replié (0, −1, 1, −2…) : bit de poids faible = signe.
#[inline(always)]
pub(super) fn read_linear(reader: &mut BitReader, bits: u32) -> io::Result<i32> {
    let value = reader.read_bits(bits)?;
    Ok(((value >> 1) as i32) ^ -((value & 1) as i32))
}
