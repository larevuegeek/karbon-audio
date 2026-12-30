//! Décodage d'un sous-flux : en-têtes, résidus, prédiction.

use super::truehd_bits::{BitReader, top_bits};
use super::truehd_checks as checks;
use super::truehd_entropy::{self as entropy, CODE_ORIGIN, Codebook};
use super::truehd_error::Error;
use super::truehd_filter::{Filter, MAX_FRAMES, Predictor};
use super::truehd_layout::MAX_CHANNELS;
use super::truehd_matrix::{Generator, Matrix, Noise, PLANES, Rematrix, Samples};
use super::truehd_units::Segment;

const MIN_BLOCK: usize = 8;
const MAX_RESIDUAL_BITS: u32 = 24;
const MAX_PREDICTION_ORDER: usize = 8;
/// Premiers 16 bits de la marque de fin de flux.
const END_OF_STREAM: u32 = 0xD234;

/// Champs qu'un en-tête de bloc peut encore modifier (un bit chacun).
mod presence {
    pub const BLOCK_SIZE: u32 = 1 << 7;
    pub const MATRICES: u32 = 1 << 6;
    pub const OUTPUT_SHIFTS: u32 = 1 << 5;
    pub const QUANT_SHIFTS: u32 = 1 << 4;
    pub const FIR: u32 = 1 << 3;
    pub const IIR: u32 = 1 << 2;
    pub const RESIDUAL_OFFSET: u32 = 1 << 1;
    pub const PRESENCE: u32 = 1;
}

#[derive(Clone, Copy)]
struct Channel {
    predictor: Predictor,
    residual_offset: i32,
    codebook: u8,
    /// Bits d'un résidu hors code de Huffman, pas de quantification compris.
    low_bits: u32,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            predictor: Predictor::default(),
            residual_offset: 0,
            codebook: 0,
            low_bits: MAX_RESIDUAL_BITS,
        }
    }
}

/// Lecture des résidus d'un canal, préparée une fois par bloc.
#[derive(Clone, Copy)]
struct ResidualCode {
    codebook: &'static Codebook,
    low_bits: u32,
    offset: i32,
    quant_shift: u32,
}

impl ResidualCode {
    fn new(channel: &Channel, quant_shift: u32) -> Self {
        let low_bits = channel.low_bits.saturating_sub(quant_shift);
        // Le code est centré : on retire l'origine de la table et la moitié de l'étendue.
        let mut offset = channel.residual_offset;
        let half = match channel.codebook {
            0 => low_bits.checked_sub(1),
            codebook => {
                offset -= CODE_ORIGIN << low_bits;
                (low_bits + 2).checked_sub(u32::from(codebook))
            }
        };
        if let Some(half) = half {
            offset -= 1 << half;
        }
        Self {
            codebook: entropy::codebook(channel.codebook),
            low_bits,
            offset,
            quant_shift,
        }
    }

    #[inline(always)]
    fn read(&self, bits: &mut BitReader<'_>, valid: &mut bool) -> i32 {
        let window = bits.window();
        let code = entropy::lookup(self.codebook, window);
        *valid &= code.is_valid();
        let length = u32::from(code.length);
        let low = top_bits(window << length, self.low_bits) as i32;
        bits.skip(length + self.low_bits);
        ((i32::from(code.value) << self.low_bits) + low).wrapping_add(self.offset)
            << self.quant_shift
    }
}

/// Ce qu'un segment a donné.
pub(crate) struct Decoded {
    pub frames: usize,
    /// Contrôle sans perte attendu pour les échantillons qui précèdent ce segment.
    pub expected_check: Option<u8>,
    pub end_of_stream: bool,
}

pub(crate) struct Substream {
    noise: Noise,
    generator: Generator,
    noise_channel_shift: u32,
    first_channel: usize,
    /// Fin des canaux codés ici.
    coded_channels: usize,
    /// Canaux de la présentation : sources et sorties des matrices. Peut être inférieur aux
    /// canaux codés (mono tiré d'un sous-flux à deux canaux).
    channels: usize,
    protected: bool,
    /// Place de chaque canal dans la présentation.
    assignment: [usize; MAX_CHANNELS],
    presence: u32,
    block_size: usize,
    matrices: Vec<Matrix>,
    output_shifts: [i32; MAX_CHANNELS],
    quant_shifts: [u32; MAX_CHANNELS],
    parameters: [Channel; MAX_CHANNELS],
    low_bits: Box<[u16; MAX_FRAMES]>,
}

impl Default for Substream {
    fn default() -> Self {
        Self {
            noise: Noise::default(),
            generator: Generator::default(),
            noise_channel_shift: 0,
            first_channel: 0,
            coded_channels: 0,
            channels: 0,
            protected: false,
            assignment: [0; MAX_CHANNELS],
            presence: 0xFF,
            block_size: MIN_BLOCK,
            matrices: Vec::new(),
            output_shifts: [0; MAX_CHANNELS],
            quant_shifts: [0; MAX_CHANNELS],
            parameters: [Channel::default(); MAX_CHANNELS],
            low_bits: Box::new([0; MAX_FRAMES]),
        }
    }
}

impl Substream {
    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn assignment(&self) -> &[usize] {
        &self.assignment[..self.channels]
    }

    pub fn output_shifts(&self) -> &[i32; MAX_CHANNELS] {
        &self.output_shifts
    }

    /// Décode les blocs d'un segment dans `samples`, de `max_frames` échantillons au plus.
    pub fn decode(
        &mut self,
        segment: Segment<'_>,
        samples: &mut Samples,
        max_frames: usize,
    ) -> Result<Decoded, Error> {
        let mut bits = BitReader::new(segment.data);
        let mut decoded = Decoded {
            frames: 0,
            expected_check: None,
            end_of_stream: false,
        };
        loop {
            if bits.read_bit() {
                let restarts = bits.read_bit();
                if restarts != (segment.restarts && decoded.frames == 0) {
                    return Err(Error::Invalid("en-tête de redémarrage inattendu ou absent"));
                }
                if restarts {
                    decoded.expected_check = Some(self.read_restart_header(&mut bits)?);
                }
                self.read_block_header(&mut bits)?;
            } else if segment.restarts && decoded.frames == 0 {
                return Err(Error::Invalid("en-tête de redémarrage absent"));
            }
            let end = decoded.frames + self.block_size;
            if end > max_frames {
                return Err(Error::Invalid("bloc plus long que l'unité"));
            }
            self.read_block(&mut bits, samples, decoded.frames..end)?;
            decoded.frames = end;
            if bits.read_bit() {
                break;
            }
        }
        bits.align(16);
        if bits.remaining() >= 32 && bits.read(16) == END_OF_STREAM {
            decoded.end_of_stream = true;
            // `110` puis 0x1234, ou `111` puis les échantillons ajoutés par l'encodeur.
            let ending = bits.read(16);
            if ending & 0x2000 != 0 {
                decoded.frames = decoded.frames.saturating_sub((ending & 0x1FFF) as usize);
            }
        }
        if bits.overrun() {
            Err(Error::Invalid("segment trop court"))
        } else {
            Ok(decoded)
        }
    }

    /// Rend l'octet de contrôle sans perte.
    fn read_restart_header(&mut self, bits: &mut BitReader<'_>) -> Result<u8, Error> {
        let start = bits.clone();
        let sync = bits.read(14);
        self.noise = match sync {
            0x31EA => Noise::Channels,
            0x31EB => Noise::Table,
            _ => return Err(Error::Unsupported("type de sous-flux")),
        };
        bits.skip(16); // Horodatage de sortie.
        self.first_channel = bits.read(4) as usize;
        self.coded_channels = bits.read(4) as usize + 1;
        self.channels = bits.read(4) as usize + 1;
        self.noise_channel_shift = bits.read(4);
        self.generator.seed = bits.read(23);
        bits.skip(4 + 5 + 5 + 5); // Bornes du décalage, des bits transmis et de la taille.
        self.protected = bits.read_bit();
        let check = bits.read(8) as u8;
        bits.skip(16);
        if self.channels.max(self.coded_channels) > MAX_CHANNELS {
            return Err(Error::Unsupported("plus de huit canaux"));
        }
        // Égalité : sous-flux sans canal propre, qui ne porte que des matrices.
        if self.first_channel > self.coded_channels {
            return Err(Error::Invalid("canaux du sous-flux"));
        }
        for place in &mut self.assignment[..self.channels] {
            *place = bits.read(6) as usize;
        }
        let crc = checks::restart_header(start.clone(), bits.position() - start.position());
        if bits.read(8) as u8 != crc {
            return Err(Error::Checksum("en-tête de redémarrage"));
        }
        let mut seen = 0u32;
        for &place in self.assignment() {
            if place >= self.channels || seen >> place & 1 != 0 {
                return Err(Error::Invalid("ordre des canaux"));
            }
            seen |= 1 << place;
        }

        // Rien ne subsiste d'avant : le décodage donne le même résultat qu'en commençant ici.
        self.presence = 0xFF;
        self.block_size = MIN_BLOCK;
        self.matrices.clear();
        self.output_shifts = [0; MAX_CHANNELS];
        self.quant_shifts = [0; MAX_CHANNELS];
        self.parameters = [Channel::default(); MAX_CHANNELS];
        Ok(check)
    }

    fn read_block_header(&mut self, bits: &mut BitReader<'_>) -> Result<(), Error> {
        if self.presence & presence::PRESENCE != 0 && bits.read_bit() {
            self.presence = bits.read(8);
        }
        let allowed = self.presence;
        let present = |bits: &mut BitReader<'_>, field| allowed & field != 0 && bits.read_bit();

        if present(bits, presence::BLOCK_SIZE) {
            self.block_size = bits.read(9) as usize;
            if self.block_size < MIN_BLOCK {
                return Err(Error::Invalid("taille de bloc"));
            }
        }
        if present(bits, presence::MATRICES) {
            self.read_matrices(bits)?;
        }
        if present(bits, presence::OUTPUT_SHIFTS) {
            for shift in &mut self.output_shifts[..self.channels] {
                *shift = bits.read_signed(4);
            }
        }
        if present(bits, presence::QUANT_SHIFTS) {
            for shift in &mut self.quant_shifts[..self.coded_channels] {
                *shift = bits.read(4);
            }
        }
        for channel in &mut self.parameters[self.first_channel..self.coded_channels] {
            if !bits.read_bit() {
                continue;
            }
            let predictor = &mut channel.predictor;
            if present(bits, presence::FIR) {
                read_filter(bits, &mut predictor.fir, false)?;
            }
            if present(bits, presence::IIR) {
                read_filter(bits, &mut predictor.iir, true)?;
            }
            let (fir, iir) = (&mut predictor.fir, &predictor.iir);
            if fir.order + iir.order > MAX_PREDICTION_ORDER {
                return Err(Error::Invalid("ordre de prédiction"));
            }
            if iir.order != 0 {
                if fir.order != 0 && fir.shift != iir.shift {
                    return Err(Error::Invalid("échelles de prédiction"));
                }
                fir.shift = iir.shift;
            }
            if present(bits, presence::RESIDUAL_OFFSET) {
                channel.residual_offset = bits.read_signed(15);
            }
            channel.codebook = bits.read(2) as u8;
            channel.low_bits = bits.read(5);
            if channel.low_bits > MAX_RESIDUAL_BITS {
                return Err(Error::Invalid("taille des résidus"));
            }
        }
        Ok(())
    }

    fn read_matrices(&mut self, bits: &mut BitReader<'_>) -> Result<(), Error> {
        self.matrices.clear();
        let sources = self.channels + if self.noise == Noise::Channels { 2 } else { 0 };
        for _ in 0..bits.read(4) {
            let mut matrix = Matrix {
                output: bits.read(4) as usize,
                ..Matrix::default()
            };
            let fraction = bits.read(4);
            if matrix.output >= self.channels || fraction > 14 {
                return Err(Error::Invalid("matrice"));
            }
            matrix.has_low_bits = bits.read_bit();
            for coefficient in &mut matrix.coefficients[..sources] {
                if bits.read_bit() {
                    *coefficient = bits.read_signed(fraction + 2) << (14 - fraction);
                }
            }
            if self.noise == Noise::Table {
                matrix.noise_shift = bits.read(4);
            }
            self.matrices.push(matrix);
        }
        Ok(())
    }

    fn read_block(
        &mut self,
        bits: &mut BitReader<'_>,
        samples: &mut [[i32; MAX_FRAMES]; PLANES],
        range: std::ops::Range<usize>,
    ) -> Result<(), Error> {
        let start = bits.position();
        let expected = if self.protected {
            start + bits.read(16) as usize
        } else {
            0
        };

        let coded = self.first_channel..self.coded_channels;
        let mut codes = [ResidualCode::new(&Channel::default(), 0); MAX_CHANNELS];
        for channel in coded.clone() {
            codes[channel] =
                ResidualCode::new(&self.parameters[channel], self.quant_shifts[channel]);
        }
        let mut valid = true;
        let low_bit_matrices = self
            .matrices
            .iter()
            .enumerate()
            .fold(0u16, |all, (index, matrix)| {
                all | u16::from(matrix.has_low_bits) << index
            });
        for frame in range.clone() {
            let mut low_bits = 0;
            if low_bit_matrices != 0 {
                for index in 0..self.matrices.len() {
                    if low_bit_matrices >> index & 1 != 0 {
                        low_bits |= u16::from(bits.read_bit()) << index;
                    }
                }
            }
            self.low_bits[frame] = low_bits;
            for (code, plane) in codes[coded.clone()].iter().zip(&mut samples[coded.clone()]) {
                plane[frame] = code.read(bits, &mut valid);
            }
        }
        if !valid || bits.overrun() {
            return Err(Error::Invalid("résidus"));
        }
        if self.protected {
            if bits.position() != expected {
                return Err(Error::Invalid("taille d'un bloc protégé"));
            }
            bits.skip(8);
        }

        for channel in coded {
            let mask = -1 << self.quant_shifts[channel];
            self.parameters[channel]
                .predictor
                .run(&mut samples[channel][range.clone()], mask);
        }
        Ok(())
    }

    /// Applique les matrices de ce sous-flux à toute l'unité. Le format permettrait d'en changer
    /// en cours d'unité, mais aucun flux connu ne le fait : les dernières lues valent partout.
    pub fn rematrix(&mut self, samples: &mut Samples, frames: usize) {
        let rematrix = Rematrix {
            matrices: &self.matrices,
            low_bits: &self.low_bits,
            quant_shifts: &self.quant_shifts,
            channels: self.channels,
            noise: self.noise,
            noise_channel_shift: self.noise_channel_shift,
        };
        rematrix.run(samples, frames, &mut self.generator);
    }
}

fn read_filter<const MAX: usize>(
    bits: &mut BitReader<'_>,
    filter: &mut Filter<MAX>,
    may_set_history: bool,
) -> Result<(), Error> {
    filter.order = bits.read(4) as usize;
    if filter.order > MAX {
        return Err(Error::Invalid("ordre de filtre"));
    }
    if filter.order == 0 {
        return Ok(());
    }
    filter.shift = bits.read(4);
    let size = bits.read(5);
    let scale = bits.read(3);
    if !(1..=16).contains(&size) || size + scale > 16 {
        return Err(Error::Invalid("coefficients de filtre"));
    }
    for coefficient in &mut filter.coefficients[..filter.order] {
        *coefficient = bits.read_signed(size) << scale;
    }
    if bits.read_bit() {
        if !may_set_history {
            return Err(Error::Invalid("passé transmis pour un filtre FIR"));
        }
        let size = bits.read(4);
        let scale = bits.read(4);
        for past in &mut filter.history[..filter.order] {
            *past = bits.read_signed(size) << scale;
        }
    }
    Ok(())
}
