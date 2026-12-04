//! ADPCM du WAV : Microsoft (code 2) et IMA/DVI (code 0x11), 4 bits par échantillon, rendus
//! en entiers 16 bits. Le flux est fait de blocs indépendants de `block_align` octets : un
//! déplacement repart du début du bloc qui contient la cible.

use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, SampleFormat};
use crate::source::format::wave::read_wave_chunks;
use std::io::{self, Read, SeekFrom};

/// Coefficients de prédiction par défaut de l'ADPCM Microsoft (×256).
const MS_COEFFICIENTS: [(i32, i32); 7] = [(256, 0), (512, -256), (0, 0), (192, 64), (240, 0), (460, -208), (392, -232)];
const MS_ADAPTATION: [i32; 16] = [230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230];
const IMA_INDEX: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143,
    157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411,
    1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variant {
    Microsoft,
    Ima,
}

impl Variant {
    /// Octets d'en-tête d'un bloc.
    fn header(self, channels: usize) -> usize {
        match self {
            Variant::Microsoft => 7 * channels,
            Variant::Ima => 4 * channels,
        }
    }

    /// Échantillons par canal d'un bloc de `bytes` octets (en-tête compris).
    fn samples(self, bytes: usize, channels: usize) -> usize {
        let body = bytes.saturating_sub(self.header(channels));
        match self {
            // Deux échantillons d'en-tête, puis un octet par échantillon et par paire de canaux.
            Variant::Microsoft => 2 + body * 2 / channels,
            // Un échantillon d'en-tête, puis des groupes de 4 octets (8 échantillons) par canal.
            Variant::Ima => 1 + body / (4 * channels) * 8,
        }
    }
}

pub(crate) struct AdpcmDecoder {
    source: Box<dyn ReadSeek>,
    variant: Variant,
    spec: AudioSpec,
    block_align: usize,
    samples_per_block: usize,
    coefficients: Vec<(i32, i32)>,
    data_offset: u64,
    data_len: u64,
    total: u64,
    /// Trame du prochain échantillon rendu.
    position: u64,
    /// Prochain bloc à lire.
    block: u64,
    /// Échantillons à sauter au début du prochain bloc (déplacement au milieu d'un bloc).
    skip: usize,
    bytes: Vec<u8>,
    planes: Vec<Vec<i32>>,
}

impl AdpcmDecoder {
    pub(crate) fn from_wave(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let chunks = read_wave_chunks(&mut source)?;
        let fmt = chunks.fmt.as_slice();
        let word = |offset: usize| fmt.get(offset..offset + 2).map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]));
        let (Some(tag), Some(channels), Some(align), Some(bits)) = (word(0), word(2), word(12), word(14)) else {
            return Err(invalid("Chunk fmt ADPCM trop court"));
        };
        let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap_or_default());
        let variant = match tag {
            2 => Variant::Microsoft,
            0x11 => Variant::Ima,
            _ => return Err(io::Error::new(io::ErrorKind::Unsupported, "Codage WAVE non pris en charge")),
        };
        if !(1..=2).contains(&channels) || rate == 0 || bits != 4 {
            return Err(invalid("Paramètres ADPCM incohérents"));
        }
        let (count, block_align) = (usize::from(channels), usize::from(align));
        if block_align <= variant.header(count) {
            return Err(invalid("Bloc ADPCM trop court"));
        }
        let fitting = variant.samples(block_align, count);
        // `wSamplesPerBlock` (extension d'au moins 2 octets) fait foi s'il tient dans le bloc.
        let declared = word(16).filter(|&size| size >= 2).and(word(18)).map(usize::from);
        let samples_per_block = declared.filter(|&samples| samples > 0 && samples <= fitting).unwrap_or(fitting);
        let coefficients = match variant {
            Variant::Microsoft => {
                let count = word(20).map_or(0, usize::from);
                let listed: Vec<(i32, i32)> = (0..count)
                    .map_while(|index| {
                        let at = 22 + index * 4;
                        Some((i32::from(word(at)? as i16), i32::from(word(at + 2)? as i16)))
                    })
                    .collect();
                if listed.len() >= MS_COEFFICIENTS.len() { listed } else { MS_COEFFICIENTS.to_vec() }
            }
            Variant::Ima => Vec::new(),
        };
        // Dernier bloc incomplet : ce qu'il contient d'échantillons entiers.
        let rest = (chunks.data_len % block_align as u64) as usize;
        let partial = if rest > variant.header(count) { variant.samples(rest, count).min(samples_per_block) } else { 0 };
        let total = chunks.data_len / block_align as u64 * samples_per_block as u64 + partial as u64;
        source.seek(SeekFrom::Start(chunks.data_offset))?;
        Ok(Self {
            source,
            variant,
            spec: AudioSpec { sample_rate: rate, channels, format: SampleFormat::Int { bits: 16 } },
            block_align,
            samples_per_block,
            coefficients,
            data_offset: chunks.data_offset,
            data_len: chunks.data_len,
            total,
            position: 0,
            block: 0,
            skip: 0,
            bytes: vec![0; block_align],
            planes: vec![vec![0; fitting.max(samples_per_block)]; count],
        })
    }

    /// Lit le bloc suivant ; renvoie ses échantillons par canal (0 : fin des données).
    fn read_block(&mut self) -> io::Result<usize> {
        let start = self.block * self.block_align as u64;
        let wanted = (self.data_len.saturating_sub(start)).min(self.block_align as u64) as usize;
        let mut filled = 0;
        while filled < wanted {
            match self.source.read(&mut self.bytes[filled..wanted]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        let channels = usize::from(self.spec.channels);
        if filled <= self.variant.header(channels) {
            return Ok(0);
        }
        self.block += 1;
        let samples = self.variant.samples(filled, channels).min(self.samples_per_block);
        let block = &self.bytes[..filled];
        match self.variant {
            Variant::Microsoft => decode_microsoft(block, channels, samples, &self.coefficients, &mut self.planes)?,
            Variant::Ima => decode_ima(block, channels, samples, &mut self.planes),
        }
        Ok(samples)
    }
}

fn sample_at(block: &[u8], offset: usize) -> i32 {
    i32::from(i16::from_le_bytes([block[offset], block[offset + 1]]))
}

/// Bloc Microsoft : prédicteur, pas et deux échantillons par canal, puis des quartets
/// (fort d'abord) alternant entre les canaux.
fn decode_microsoft(block: &[u8], channels: usize, samples: usize, coefficients: &[(i32, i32)], planes: &mut [Vec<i32>]) -> io::Result<()> {
    let mut predictors = [(0, 0); 2];
    let (mut delta, mut newer, mut older) = ([0i32; 2], [0i32; 2], [0i32; 2]);
    for channel in 0..channels {
        predictors[channel] = *coefficients.get(usize::from(block[channel])).ok_or_else(|| invalid("Prédicteur ADPCM inconnu"))?;
        delta[channel] = sample_at(block, channels + 2 * channel);
        newer[channel] = sample_at(block, 3 * channels + 2 * channel);
        older[channel] = sample_at(block, 5 * channels + 2 * channel);
        planes[channel][0] = older[channel];
        if samples > 1 {
            planes[channel][1] = newer[channel];
        }
    }
    let nibbles = block[7 * channels..].iter().flat_map(|&byte| [byte >> 4, byte & 0x0F]);
    for (index, nibble) in nibbles.enumerate() {
        let (frame, channel) = (2 + index / channels, index % channels);
        if frame >= samples {
            break;
        }
        let (first, second) = predictors[channel];
        let signed = i32::from(nibble) - if nibble >= 8 { 16 } else { 0 };
        let predicted = ((newer[channel] * first + older[channel] * second) >> 8) + signed * delta[channel];
        let sample = predicted.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        older[channel] = newer[channel];
        newer[channel] = sample;
        delta[channel] = ((MS_ADAPTATION[usize::from(nibble)] * delta[channel]) >> 8).max(16);
        planes[channel][frame] = sample;
    }
    Ok(())
}

/// Bloc IMA : échantillon initial et indice de pas par canal, puis par groupes de 4 octets
/// (8 quartets, faible d'abord) pour chaque canal à tour de rôle.
fn decode_ima(block: &[u8], channels: usize, samples: usize, planes: &mut [Vec<i32>]) {
    let (mut predictor, mut index) = ([0i32; 2], [0i32; 2]);
    for channel in 0..channels {
        predictor[channel] = sample_at(block, 4 * channel);
        index[channel] = i32::from(block[4 * channel + 2]).clamp(0, 88);
        planes[channel][0] = predictor[channel];
    }
    for (group, bytes) in block[4 * channels..].chunks_exact(4).enumerate() {
        let (round, channel) = (group / channels, group % channels);
        for (position, nibble) in bytes.iter().flat_map(|&byte| [byte & 0x0F, byte >> 4]).enumerate() {
            let frame = 1 + round * 8 + position;
            if frame >= samples {
                break;
            }
            let step = IMA_STEPS[index[channel] as usize];
            let mut difference = step >> 3;
            if nibble & 4 != 0 {
                difference += step;
            }
            if nibble & 2 != 0 {
                difference += step >> 1;
            }
            if nibble & 1 != 0 {
                difference += step >> 2;
            }
            let moved = if nibble & 8 != 0 { predictor[channel] - difference } else { predictor[channel] + difference };
            predictor[channel] = moved.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
            index[channel] = (index[channel] + IMA_INDEX[usize::from(nibble)]).clamp(0, 88);
            planes[channel][frame] = predictor[channel];
        }
    }
}

impl AudioDecoder for AdpcmDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.total)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        loop {
            if self.position >= self.total {
                return Ok(None);
            }
            let samples = self.read_block()?;
            if samples == 0 {
                // Fichier raccourci depuis l'ouverture.
                self.total = self.position;
                return Ok(None);
            }
            let skip = std::mem::take(&mut self.skip).min(samples);
            let frames = (samples - skip).min((self.total - self.position) as usize);
            if frames == 0 {
                continue;
            }
            if skip > 0 {
                for plane in &mut self.planes {
                    plane.copy_within(skip..skip + frames, 0);
                }
            }
            self.position += frames as u64;
            return Ok(Some(AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Int(&self.planes) }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.total);
        let per_block = self.samples_per_block as u64;
        self.block = target / per_block;
        self.skip = (target % per_block) as usize;
        self.source.seek(SeekFrom::Start(self.data_offset + self.block * self.block_align as u64))?;
        self.position = target;
        Ok(target)
    }
}

#[cfg(test)]
#[path = "adpcm_decoder_tests.rs"]
mod tests;
