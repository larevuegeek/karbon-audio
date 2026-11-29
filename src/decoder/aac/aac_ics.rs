//! individual_channel_stream (ISO/IEC 14496-3, 4.4.2.7) : ics_info, sections, facteurs
//! d'échelle, impulsions, TNS et données spectrales, puis quantification inverse et
//! substitution de bruit (PNS).

use super::aac_filterbank::{EIGHT_SHORT, ONLY_LONG};
use super::aac_huffman::{Codebook, Codebooks, field, magnitude, nonzero};
use super::aac_tables::BandTables;
use super::aac_tns::Tns;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;
use std::sync::OnceLock;

pub(crate) const ZERO_HCB: u8 = 0;
pub(crate) const ESC_HCB: u8 = 11;
pub(crate) const NOISE_HCB: u8 = 13;
pub(crate) const INTENSITY_HCB2: u8 = 14;
pub(crate) const INTENSITY_HCB: u8 = 15;

/// Bandes par groupe dans les tableaux par bande : 51 bandes longues, 15 courtes × 8 groupes.
pub(crate) const GROUP_STRIDE: usize = 16;
pub(crate) const MAX_BAND_SLOTS: usize = 8 * GROUP_STRIDE;
const LONG_BAND_SLOTS: usize = 64;
const BAND_SLOTS: usize = if LONG_BAND_SLOTS > MAX_BAND_SLOTS { LONG_BAND_SLOTS } else { MAX_BAND_SLOTS };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IcsInfo {
    pub window_sequence: u8,
    /// Forme KBD plutôt que sinus.
    pub window_shape: bool,
    pub max_sfb: usize,
    pub num_windows: usize,
    pub num_groups: usize,
    pub group_length: [u8; 8],
}

impl Default for IcsInfo {
    fn default() -> Self {
        Self {
            window_sequence: ONLY_LONG,
            window_shape: false,
            max_sfb: 0,
            num_windows: 1,
            num_groups: 1,
            group_length: [1, 0, 0, 0, 0, 0, 0, 0],
        }
    }
}

impl IcsInfo {
    pub(crate) fn read(reader: &mut BitReader<'_>, tables: &BandTables) -> io::Result<Self> {
        if reader.read_bit()? {
            return Err(invalid_data("Bit réservé de ics_info AAC positionné"));
        }
        let mut info = Self {
            window_sequence: reader.read_bits(2)? as u8,
            window_shape: reader.read_bit()?,
            ..Self::default()
        };
        if info.is_short() {
            info.max_sfb = reader.read_bits(4)? as usize;
            let grouping = reader.read_bits(7)?;
            info.num_windows = 8;
            for bit in (0..7).rev() {
                if grouping >> bit & 1 != 0 {
                    info.group_length[info.num_groups - 1] += 1;
                } else {
                    info.group_length[info.num_groups] = 1;
                    info.num_groups += 1;
                }
            }
        } else {
            info.max_sfb = reader.read_bits(6)? as usize;
            if reader.read_bit()? {
                return Err(unsupported("Prédiction AAC (Main, LTP) non prise en charge"));
            }
        }
        if info.max_sfb + 1 > info.bands(tables).len() {
            return Err(invalid_data("max_sfb AAC hors des bandes de la fréquence"));
        }
        Ok(info)
    }

    #[inline]
    pub(crate) fn is_short(&self) -> bool {
        self.window_sequence == EIGHT_SHORT
    }

    #[inline]
    pub(crate) fn bands(&self, tables: &BandTables) -> &'static [u16] {
        if self.is_short() { tables.short } else { tables.long }
    }

    #[inline]
    pub(crate) fn window_length(&self, tables: &BandTables) -> usize {
        if self.is_short() { tables.frame_length / 8 } else { tables.frame_length }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Pulse {
    count: usize,
    /// Positions absolues (déjà cumulées) et amplitudes.
    position: [u16; 4],
    amplitude: [u8; 4],
}

/// Générateur pseudo-aléatoire du PNS : congruence linéaire de Numerical Recipes, graine et
/// tirage (16 bits de poids fort) identiques à Symphonia et FFmpeg pour des bruits comparables.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Lcg(u32);

impl Default for Lcg {
    fn default() -> Self {
        Self(0x1F2E_3D4C)
    }
}

impl Lcg {
    #[inline(always)]
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from(((self.0 as i32) >> 16) as i16)
    }
}

/// Un canal lu : informations de fenêtre, types et facteurs par bande, valeurs quantifiées.
pub(crate) struct ChannelStream {
    pub info: IcsInfo,
    /// Livre de codes par bande, index `groupe × GROUP_STRIDE + bande` (bande seule en long).
    pub band_type: [u8; BAND_SLOTS],
    /// Facteur d'échelle, position d'intensité ou énergie de bruit selon le type de bande.
    pub scalefactor: [i16; BAND_SLOTS],
    pulse: Option<Pulse>,
    /// Au moins une bande PNS dans la trame.
    has_noise: bool,
    pub tns: Tns,
    pub quant: Vec<i32>,
}

/// Index de bande d'un groupe dans les tableaux par bande.
#[inline(always)]
pub(crate) fn band_slot(group: usize, band: usize) -> usize {
    group * GROUP_STRIDE + band
}

/// Tables de quantification inverse : |q|^(4/3) et gains 2^((sf - 100) / 4).
struct Dequantization {
    pow43: Box<[f32; MAX_QUANT + 1]>,
    gain: [f32; 256],
    /// Indexé par énergie + 100 (énergie de bruit de -100 à 155).
    noise_gain: [f32; 256],
    /// Indexé par position + 155 : 0,5^(position / 4).
    intensity: [f32; 256],
}

/// Valeur quantifiée maximale : échappement (8191) plus une impulsion (15).
const MAX_QUANT: usize = 8191 + 15;

fn dequantization() -> &'static Dequantization {
    static TABLES: OnceLock<Dequantization> = OnceLock::new();
    TABLES.get_or_init(|| Dequantization {
        pow43: Box::new(std::array::from_fn(|value| (value as f64).powf(4.0 / 3.0) as f32)),
        gain: std::array::from_fn(|sf| 2f64.powf(0.25 * (sf as f64 - 100.0)) as f32),
        noise_gain: std::array::from_fn(|index| 2f64.powf(0.25 * (index as f64 - 100.0)) as f32),
        intensity: std::array::from_fn(|index| 0.5f64.powf(0.25 * (index as f64 - 155.0)) as f32),
    })
}

/// Gain d'une bande d'intensité, sens compris (livre 14 : opposition de phase).
pub(crate) fn intensity_scale(stream: &ChannelStream, slot: usize) -> f32 {
    let position = usize::try_from(i32::from(stream.scalefactor[slot]) + 155).unwrap_or(0);
    let scale = dequantization().intensity.get(position).copied().unwrap_or(0.0);
    if stream.band_type[slot] == INTENSITY_HCB2 { -scale } else { scale }
}

impl ChannelStream {
    pub(crate) fn new(frame_length: usize) -> Box<Self> {
        Box::new(Self {
            info: IcsInfo::default(),
            band_type: [0; BAND_SLOTS],
            scalefactor: [0; BAND_SLOTS],
            pulse: None,
            has_noise: false,
            tns: Tns::default(),
            quant: vec![0; frame_length],
        })
    }

    /// Lit individual_channel_stream ; `common` : ics_info commun d'un CPE.
    pub(crate) fn read(
        &mut self,
        reader: &mut BitReader<'_>,
        common: Option<&IcsInfo>,
        tables: &BandTables,
        books: &Codebooks,
        max_tns_order: usize,
        coefficients: &mut [f32],
    ) -> io::Result<()> {
        let global_gain = reader.read_bits(8)? as i32;
        self.info = match common {
            Some(info) => *info,
            None => IcsInfo::read(reader, tables)?,
        };
        self.read_sections(reader)?;
        self.read_scalefactors(reader, global_gain, books)?;

        self.pulse = None;
        if reader.read_bit()? {
            if self.info.is_short() {
                return Err(invalid_data("Impulsions AAC dans une fenêtre courte"));
            }
            let count = reader.read_bits(2)? as usize + 1;
            let start_band = reader.read_bits(6)? as usize;
            let bands = self.info.bands(tables);
            let mut position = usize::from(
                *bands.get(start_band).filter(|_| start_band < bands.len() - 1).ok_or_else(|| invalid_data("Bande d'impulsion AAC hors limites"))?,
            );
            let mut pulse = Pulse {
                count,
                ..Pulse::default()
            };
            for index in 0..count {
                position += reader.read_bits(5)? as usize;
                if position >= tables.frame_length {
                    return Err(invalid_data("Impulsion AAC hors de la trame"));
                }
                pulse.position[index] = position as u16;
                pulse.amplitude[index] = reader.read_bits(4)? as u8;
            }
            self.pulse = Some(pulse);
        }

        self.tns.present = false;
        if reader.read_bit()? {
            self.tns.read(reader, &self.info, max_tns_order)?;
        }
        if reader.read_bit()? {
            return Err(unsupported("Contrôle de gain AAC (SSR) non pris en charge"));
        }
        self.read_spectrum(reader, tables, books, coefficients)
    }

    fn read_sections(&mut self, reader: &mut BitReader<'_>) -> io::Result<()> {
        let (length_bits, escape) = if self.info.is_short() { (3, 7) } else { (5, 31) };
        let max_sfb = self.info.max_sfb;
        self.has_noise = false;
        for group in 0..self.info.num_groups {
            let types = &mut self.band_type[band_slot(group, 0)..band_slot(group, 0) + max_sfb];
            let mut band = 0;
            while band < max_sfb {
                let book = reader.read_bits(4)? as u8;
                if book == 12 {
                    return Err(invalid_data("Livre de codes AAC réservé"));
                }
                let mut length = 0;
                loop {
                    let increment = reader.read_bits(length_bits)? as usize;
                    length += increment;
                    if increment != escape {
                        break;
                    }
                }
                let end = band + length;
                if end > max_sfb {
                    return Err(invalid_data("Section AAC au-delà de max_sfb"));
                }
                types[band..end].fill(book);
                self.has_noise |= book == NOISE_HCB && end > band;
                band = end;
            }
        }
        Ok(())
    }

    fn read_scalefactors(&mut self, reader: &mut BitReader<'_>, global_gain: i32, books: &Codebooks) -> io::Result<()> {
        let mut scalefactor = global_gain;
        let mut position = 0i32;
        let mut energy = global_gain - 90;
        let mut first_noise = true;
        for group in 0..self.info.num_groups {
            for band in 0..self.info.max_sfb {
                let slot = band_slot(group, band);
                let value = match self.band_type[slot] {
                    ZERO_HCB => 0,
                    INTENSITY_HCB | INTENSITY_HCB2 => {
                        position += books.scalefactor.decode(reader)? as i32 - 60;
                        if !(-155..=100).contains(&position) {
                            return Err(invalid_data("Position d'intensité AAC hors limites"));
                        }
                        position
                    }
                    NOISE_HCB => {
                        if first_noise {
                            first_noise = false;
                            energy += reader.read_bits(9)? as i32 - 256;
                        } else {
                            energy += books.scalefactor.decode(reader)? as i32 - 60;
                        }
                        if !(-100..=155).contains(&energy) {
                            return Err(invalid_data("Énergie de bruit AAC hors limites"));
                        }
                        energy
                    }
                    _ => {
                        scalefactor += books.scalefactor.decode(reader)? as i32 - 60;
                        if !(0..=255).contains(&scalefactor) {
                            return Err(invalid_data("Facteur d'échelle AAC hors limites"));
                        }
                        scalefactor
                    }
                };
                self.scalefactor[slot] = value as i16;
            }
        }
        Ok(())
    }

    /// Données spectrales, quantifiées et déquantifiées au fil de la lecture.
    fn read_spectrum(
        &mut self,
        reader: &mut BitReader<'_>,
        tables: &BandTables,
        books: &Codebooks,
        coefficients: &mut [f32],
    ) -> io::Result<()> {
        // `quant` n'est relu que dans les bandes codées : inutile de le remettre à zéro.
        coefficients.fill(0.0);
        let dequant = dequantization();
        let (gains, pow43) = (&dequant.gain, &*dequant.pow43);
        let bands = self.info.bands(tables);
        let window_length = self.info.window_length(tables);
        let mut window = 0;
        for group in 0..self.info.num_groups {
            let windows = usize::from(self.info.group_length[group]);
            for band in 0..self.info.max_sfb {
                let slot = band_slot(group, band);
                let book = self.band_type[slot];
                if book == ZERO_HCB || book > ESC_HCB {
                    continue;
                }
                let gain = gains[usize::from(self.scalefactor[slot] as u8)];
                let (start, end) = (usize::from(bands[band]), usize::from(bands[band + 1]));
                for offset in (window..window + windows).map(|window| window * window_length) {
                    let range = offset + start..offset + end;
                    let (Some(values), Some(target)) = (self.quant.get_mut(range.clone()), coefficients.get_mut(range)) else {
                        return Err(invalid_data("Bande AAC hors de la trame"));
                    };
                    read_band(reader, books, book, values, target, gain, pow43)?;
                }
            }
            window += windows;
        }
        Ok(())
    }

    /// Termine la quantification inverse : impulsions, puis bandes de bruit tirées sur `lcg`.
    pub(crate) fn finish(&mut self, coefficients: &mut [f32], lcg: &mut Lcg, tables: &BandTables) {
        let dequant = dequantization();
        let bands = self.info.bands(tables);
        if let Some(pulse) = self.pulse {
            for index in 0..pulse.count {
                let position = usize::from(pulse.position[index]);
                // Bande de l'impulsion (fenêtre longue) : seules les bandes codées sont concernées.
                let Some(band) = bands.windows(2).position(|edges| usize::from(edges[1]) > position) else {
                    continue;
                };
                let book = self.band_type[band];
                if band >= self.info.max_sfb || book == ZERO_HCB || book > ESC_HCB {
                    continue;
                }
                let (Some(value), Some(target)) = (self.quant.get_mut(position), coefficients.get_mut(position)) else {
                    continue;
                };
                let amplitude = i32::from(pulse.amplitude[index]);
                *value += if *value > 0 { amplitude } else { -amplitude };
                let gain = dequant.gain[usize::from(self.scalefactor[band] as u8)];
                *target = dequantize(*value, gain, &dequant.pow43);
            }
        }
        if !self.has_noise {
            return;
        }
        let window_length = self.info.window_length(tables);
        let mut window = 0;
        for group in 0..self.info.num_groups {
            let windows = usize::from(self.info.group_length[group]);
            for band in 0..self.info.max_sfb {
                let slot = band_slot(group, band);
                if self.band_type[slot] != NOISE_HCB {
                    continue;
                }
                let index = (i32::from(self.scalefactor[slot]) + 100) as usize;
                let gain = dequant.noise_gain.get(index).copied().unwrap_or(0.0);
                let (start, end) = (usize::from(bands[band]), usize::from(bands[band + 1]));
                for offset in (window..window + windows).map(|window| window * window_length) {
                    if let Some(target) = coefficients.get_mut(offset + start..offset + end) {
                        fill_noise(target, lcg, gain);
                    }
                }
            }
            window += windows;
        }
    }
}

/// sign(q) · |q|^(4/3) · gain, sans branche : les signes, aléatoires, déjoueraient la prédiction.
#[inline(always)]
fn dequantize(value: i32, gain: f32, pow43: &[f32; MAX_QUANT + 1]) -> f32 {
    let magnitude = (value.unsigned_abs() as usize).min(MAX_QUANT);
    (pow43[magnitude] * gain).copysign(value as f32)
}

fn fill_noise(target: &mut [f32], lcg: &mut Lcg, gain: f32) {
    let mut energy = 0.0f32;
    for value in target.iter_mut() {
        *value = lcg.next();
        energy += *value * *value;
    }
    if energy > 0.0 {
        let scale = gain / energy.sqrt();
        for value in target.iter_mut() {
            *value *= scale;
        }
    }
}

/// Valeurs d'un mot non signé : chaque valeur non nulle prend, dans l'ordre, le prochain bit
/// de `signs` (aligné à gauche). Sans branche : les signes, aléatoires, déjoueraient la
/// prédiction.
#[inline(always)]
fn signed_values(packed: u32, mut signs: u32, values: &mut [i32]) {
    for (index, value) in values.iter_mut().enumerate() {
        let amplitude = magnitude(packed, index as u32) as i32;
        let present = u32::from(amplitude != 0);
        let negative = ((signs >> 31) & present) as i32;
        signs <<= present;
        *value = (amplitude ^ -negative) + negative;
    }
}

fn read_escape(reader: &mut BitReader<'_>) -> io::Result<i32> {
    let prefix = (reader.peek_bits(9) << 23).leading_ones();
    if prefix > 8 {
        return Err(invalid_data("Échappement AAC trop long"));
    }
    reader.consume(prefix + 1)?;
    let width = prefix + 4;
    Ok(((1u32 << width) + reader.read_bits(width)?) as i32)
}

/// Lit une bande : une seule consultation de 32 bits couvre le mot de code (16 bits au plus)
/// et ses bits de signe (4 au plus). Une version spécialisée par famille de livres.
fn read_band(
    reader: &mut BitReader<'_>,
    books: &Codebooks,
    book: u8,
    values: &mut [i32],
    target: &mut [f32],
    gain: f32,
    pow43: &[f32; MAX_QUANT + 1],
) -> io::Result<()> {
    let codebook = &books.spectrum[usize::from(book - 1)];
    let band = Band { values, target, gain, pow43 };
    match book {
        1 | 2 => read_words::<4, false, false>(reader, codebook, band),
        3 | 4 => read_words::<4, true, false>(reader, codebook, band),
        5 | 6 => read_words::<2, false, false>(reader, codebook, band),
        7..=10 => read_words::<2, true, false>(reader, codebook, band),
        _ => read_words::<2, true, true>(reader, codebook, band),
    }
}

struct Band<'a> {
    values: &'a mut [i32],
    target: &'a mut [f32],
    gain: f32,
    pow43: &'a [f32; MAX_QUANT + 1],
}

/// Mots de `WIDTH` valeurs, signées dans le mot ou suivies de leurs bits de signe (`UNSIGNED`),
/// avec échappement éventuel (`ESCAPE`, livre 11).
#[inline(always)]
fn read_words<const WIDTH: usize, const UNSIGNED: bool, const ESCAPE: bool>(
    reader: &mut BitReader<'_>,
    codebook: &Codebook,
    band: Band<'_>,
) -> io::Result<()> {
    let groups = band.values.chunks_exact_mut(WIDTH).zip(band.target.chunks_exact_mut(WIDTH));
    for (group, coefficients) in groups {
        let window = reader.peek_bits(32);
        let (packed, length) = codebook.lookup(window);
        if length == 0 {
            return Err(invalid_data("Mot de code Huffman AAC invalide"));
        }
        let mut decoded = [0i32; WIDTH];
        if UNSIGNED {
            signed_values(packed, window << length, &mut decoded);
            reader.consume(length + nonzero(packed))?;
        } else {
            for (index, value) in decoded.iter_mut().enumerate() {
                *value = field(packed, index as u32);
            }
            reader.consume(length)?;
        }
        if ESCAPE {
            for value in decoded.iter_mut() {
                if value.unsigned_abs() == 16 {
                    let escaped = read_escape(reader)?;
                    *value = if *value < 0 { -escaped } else { escaped };
                }
            }
        }
        group.copy_from_slice(&decoded);
        for (coefficient, &value) in coefficients.iter_mut().zip(decoded.iter()) {
            *coefficient = dequantize(value, band.gain, band.pow43);
        }
    }
    Ok(())
}
