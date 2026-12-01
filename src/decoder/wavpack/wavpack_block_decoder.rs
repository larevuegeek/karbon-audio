//! Décodage d'un bloc WavPack (un ou deux canaux) : lecture des métadonnées, résidus,
//! passes de décorrélation, stéréo conjointe, puis remise en forme (décalage, entiers 32 bits,
//! flottants, bornes du mode hybride). Chaque bloc se décode seul : aucun état ne passe au
//! suivant. Renvoie si la somme de contrôle de l'en-tête (et celle des bits complémentaires)
//! concorde.

use crate::decoder::lsb_bit_reader::LsbBitReader;
use super::wavpack_decorrelation::{DecorrPass, MAX_PASSES, decorrelate_mono, decorrelate_stereo};
use super::wavpack_dsd::decode_dsd_block;
use super::wavpack_math::exp2_le16;
use super::wavpack_words::WordsDecoder;
use crate::decoder::{invalid_data, unsupported};
use crate::source::format::wavpack::{
    BYTES_STORED, BlockHeader, FALSE_STEREO, FLOAT_DATA, HYBRID_FLAG, ID_DECORR_SAMPLES, ID_DECORR_TERMS,
    ID_DECORR_WEIGHTS, ID_DSD_BLOCK, ID_ENTROPY_VARS, ID_FLOAT_INFO, ID_HYBRID_PROFILE, ID_INT32_INFO, ID_WV_BITSTREAM,
    ID_WVX_BITSTREAM, INT32_DATA, JOINT_STEREO, MONO_FLAG, SHIFT_LSB, sub_blocks,
};
use std::io;

/// Plans de sortie des canaux du bloc (un ou deux), d'au moins `block_samples` éléments.
pub(crate) enum BlockOutput<'a> {
    Int(&'a mut [Vec<i32>]),
    Float(&'a mut [Vec<f32>]),
    Dsd(&'a mut [Vec<u8>]),
}

/// `ID_INT32_INFO` : bits complémentaires transmis à part, ou bits de poids faible constants.
#[derive(Debug, Clone, Copy, Default)]
struct Int32Info {
    sent_bits: u32,
    zeros: u32,
    ones: u32,
    dups: u32,
}

/// `ID_FLOAT_INFO`.
#[derive(Debug, Clone, Copy, Default)]
struct FloatInfo {
    flags: u8,
    shift: u32,
    max_exp: i32,
}

const FLOAT_SHIFT_ONES: u8 = 1;
const FLOAT_SHIFT_SAME: u8 = 2;
const FLOAT_SHIFT_SENT: u8 = 4;
const FLOAT_ZEROS_SENT: u8 = 8;
const FLOAT_NEG_ZEROS: u8 = 0x10;

/// Bits complémentaires (`ID_WVX_BITSTREAM`) et leur somme de contrôle.
struct ExtraBits<'a> {
    reader: LsbBitReader<'a>,
    expected: u32,
    crc: u32,
}

#[derive(Default)]
pub(crate) struct BlockDecoder {
    passes: Vec<DecorrPass>,
    words: WordsDecoder,
    buffer: Vec<i32>,
    floats: Vec<f32>,
}

/// Lecteur des valeurs 16 bits successives d'un sous-bloc ; 0 au-delà de la fin.
struct Words16<'a>(&'a [u8]);

impl Words16<'_> {
    fn next(&mut self) -> i32 {
        match self.0.split_at_checked(2) {
            Some((bytes, rest)) => {
                self.0 = rest;
                exp2_le16(bytes)
            }
            None => {
                self.0 = &[];
                0
            }
        }
    }
}

/// Poids initial rangé sur 8 bits signés.
fn restore_weight(byte: u8) -> i32 {
    let weight = i32::from(byte as i8) << 3;
    if weight > 0 { weight + ((weight + 64) >> 7) } else { weight }
}

impl BlockDecoder {
    pub(crate) fn decode(&mut self, header: &BlockHeader, data: &[u8], output: BlockOutput<'_>) -> io::Result<bool> {
        let flags = header.flags;
        let samples = header.block_samples as usize;
        let stereo_in = flags & (MONO_FLAG | FALSE_STEREO) == 0;
        self.words.reset(header);
        self.passes.clear();
        let mut entropy = false;
        let mut hybrid_profile = false;
        let mut bitstream = None;
        let mut extra = None;
        let mut int32 = Int32Info::default();
        let mut float = None;
        let mut dsd = None;
        for (id, content) in sub_blocks(data) {
            match id {
                ID_DECORR_TERMS => {
                    if content.len() > MAX_PASSES {
                        return Err(invalid_data("Trop de passes de décorrélation WavPack"));
                    }
                    for &byte in content.iter().rev() {
                        self.passes.push(DecorrPass::from_byte(byte, stereo_in)?);
                    }
                }
                ID_DECORR_WEIGHTS => {
                    let count = if stereo_in { content.len() / 2 } else { content.len() };
                    if count > self.passes.len() {
                        return Err(invalid_data("Poids de décorrélation WavPack en trop"));
                    }
                    // Aucune passe (bloc de poids vide) : rien à pondérer.
                    let Some(last) = self.passes.len().checked_sub(1) else { continue };
                    let step = if stereo_in { 2 } else { 1 };
                    for (index, bytes) in content.chunks_exact(step).take(count).enumerate() {
                        let pass = &mut self.passes[last - index];
                        pass.weight_a = restore_weight(bytes[0]);
                        if stereo_in {
                            pass.weight_b = restore_weight(bytes[1]);
                        }
                    }
                }
                ID_DECORR_SAMPLES => {
                    let mut values = Words16(content);
                    for pass in self.passes.iter_mut().rev() {
                        if values.0.is_empty() {
                            break;
                        }
                        if pass.term > 8 {
                            pass.samples_a[0] = values.next();
                            pass.samples_a[1] = values.next();
                            if stereo_in {
                                pass.samples_b[0] = values.next();
                                pass.samples_b[1] = values.next();
                            }
                        } else if pass.term < 0 {
                            pass.samples_a[0] = values.next();
                            pass.samples_b[0] = values.next();
                        } else {
                            for index in 0..pass.term as usize {
                                pass.samples_a[index] = values.next();
                                if stereo_in {
                                    pass.samples_b[index] = values.next();
                                }
                            }
                        }
                    }
                }
                ID_ENTROPY_VARS => {
                    self.words.read_entropy_vars(content)?;
                    entropy = true;
                }
                ID_HYBRID_PROFILE => {
                    self.words.read_hybrid_profile(content)?;
                    hybrid_profile = true;
                }
                ID_INT32_INFO if content.len() >= 4 => {
                    int32 = Int32Info {
                        sent_bits: u32::from(content[0]),
                        zeros: u32::from(content[1]),
                        ones: u32::from(content[2]),
                        dups: u32::from(content[3]),
                    };
                    if int32.sent_bits > 30 || int32.zeros + int32.ones + int32.dups > 31 {
                        return Err(invalid_data("Paramètres entiers WavPack invalides"));
                    }
                }
                ID_FLOAT_INFO if content.len() >= 4 => {
                    if content[1] > 31 {
                        return Err(invalid_data("Paramètres flottants WavPack invalides"));
                    }
                    float = Some(FloatInfo { flags: content[0], shift: u32::from(content[1]), max_exp: i32::from(content[2]) });
                }
                ID_WV_BITSTREAM => bitstream = Some(content),
                ID_WVX_BITSTREAM if content.len() > 4 => {
                    extra = Some(ExtraBits {
                        reader: LsbBitReader::new(&content[4..]),
                        expected: u32::from_le_bytes(content[..4].try_into().unwrap()),
                        crc: u32::MAX,
                    });
                }
                ID_DSD_BLOCK => dsd = Some(content),
                // Sous-bloc obligatoire inconnu : le bloc ne peut pas être décodé fidèlement.
                0x0F..=0x1F => return Err(unsupported("Métadonnée WavPack inconnue")),
                _ => {}
            }
        }

        if header.is_dsd() {
            let BlockOutput::Dsd(planes) = output else {
                return Err(invalid_data("Bloc DSD WavPack dans un flux PCM"));
            };
            let content = dsd.ok_or_else(|| invalid_data("Données DSD WavPack absentes"))?;
            let crc = match planes {
                [left] => decode_dsd_block(content, &mut left[..samples], None)?,
                [left, right, ..] if stereo_in => decode_dsd_block(content, &mut left[..samples], Some(&mut right[..samples]))?,
                [left, right, ..] => {
                    let crc = decode_dsd_block(content, &mut left[..samples], None)?;
                    right[..samples].copy_from_slice(&left[..samples]);
                    crc
                }
                [] => return Err(invalid_data("Bloc WavPack sans canal")),
            };
            return Ok(crc == header.crc);
        }

        let bitstream = bitstream.ok_or_else(|| invalid_data("Flux de bits WavPack absent"))?;
        if !entropy {
            return Err(invalid_data("Médianes WavPack absentes"));
        }
        let hybrid = flags & HYBRID_FLAG != 0;
        if hybrid && !hybrid_profile {
            return Err(invalid_data("Profil hybride WavPack absent"));
        }
        let values = samples * if stereo_in { 2 } else { 1 };
        self.buffer.clear();
        self.buffer.resize(values, 0);
        let mut reader = LsbBitReader::new(bitstream);
        self.words.decode(&mut reader, &mut self.buffer)?;
        if stereo_in {
            decorrelate_stereo(&mut self.passes, &mut self.buffer);
            if flags & JOINT_STEREO != 0 {
                for frame in self.buffer.as_chunks_mut::<2>().0 {
                    frame[1] = frame[1].wrapping_sub(frame[0] >> 1);
                    frame[0] = frame[0].wrapping_add(frame[1]);
                }
            }
        } else {
            decorrelate_mono(&mut self.passes, &mut self.buffer);
        }
        let crc = self.buffer.iter().fold(u32::MAX, |crc, &value| crc.wrapping_mul(3).wrapping_add(value as u32));
        let mut valid = crc == header.crc;

        match output {
            BlockOutput::Int(planes) => {
                if flags & FLOAT_DATA != 0 {
                    return Err(invalid_data("Bloc flottant WavPack dans un flux entier"));
                }
                self.fix_integers(flags, int32, extra.as_mut());
                write_planes(&self.buffer, planes, samples, stereo_in, |value| value);
            }
            BlockOutput::Float(planes) => {
                let info = float.filter(|_| flags & FLOAT_DATA != 0).ok_or_else(|| invalid_data("Paramètres flottants WavPack absents"))?;
                self.floats.clear();
                let mut extra = extra.as_mut();
                self.floats.extend(self.buffer.iter().map(|&value| float_value(value, info, extra.as_deref_mut())));
                write_planes(&self.floats, planes, samples, stereo_in, |value| value);
            }
            BlockOutput::Dsd(_) => return Err(invalid_data("Bloc PCM WavPack dans un flux DSD")),
        }
        if let Some(extra) = &extra {
            valid &= extra.crc == extra.expected;
        }
        Ok(valid)
    }

    /// Entiers : bits de poids faible constants ou transmis à part, décalage de l'en-tête,
    /// bornes du format en mode hybride.
    fn fix_integers(&mut self, flags: u32, info: Int32Info, extra: Option<&mut ExtraBits>) {
        let mut shift = (flags >> SHIFT_LSB) & 0x1F;
        let lossy = flags & HYBRID_FLAG != 0;
        let Int32Info { sent_bits, mut zeros, mut ones, mut dups } = info;
        let transform = |value: i32, zeros: u32, ones: u32, dups: u32| -> i32 {
            if zeros > 0 {
                value.wrapping_shl(zeros)
            } else if ones > 0 {
                value.wrapping_add(1).wrapping_shl(ones).wrapping_sub(1)
            } else if dups > 0 {
                let low = value & 1;
                value.wrapping_add(low).wrapping_shl(dups).wrapping_sub(low)
            } else {
                value
            }
        };
        if flags & INT32_DATA != 0 {
            if let Some(extra) = extra {
                let mask = (1u32 << sent_bits).wrapping_sub(1);
                for value in &mut self.buffer {
                    let bits = extra.reader.read_bits(sent_bits);
                    let combined = (value.wrapping_shl(sent_bits) as u32 | (bits & mask)) as i32;
                    *value = transform(combined, zeros, ones, dups);
                    extra.crc = extra.crc.wrapping_mul(9).wrapping_add((*value as u32 & 0xFFFF).wrapping_mul(3)).wrapping_add((*value as u32 >> 16) & 0xFFFF);
                }
            } else if sent_bits == 0 && zeros + ones + dups > 0 {
                // Hybride 32 bits : une part des bits constants passe dans le décalage, borné.
                while lossy && flags & BYTES_STORED == 3 && shift < 8 {
                    if zeros > 0 {
                        zeros -= 1;
                    } else if ones > 0 {
                        ones -= 1;
                    } else if dups > 0 {
                        dups -= 1;
                    } else {
                        break;
                    }
                    shift += 1;
                }
                for value in &mut self.buffer {
                    *value = transform(*value, zeros, ones, dups);
                }
            } else {
                shift += zeros + sent_bits + ones + dups;
            }
        }
        if lossy {
            let (min, max) = match flags & BYTES_STORED {
                0 => (-128 >> shift, 127 >> shift),
                1 => (-32_768 >> shift, 32_767 >> shift),
                2 => (-8_388_608 >> shift, 8_388_607 >> shift),
                _ => (i32::MIN >> shift.min(31), i32::MAX >> shift.min(31)),
            };
            for value in &mut self.buffer {
                *value = (*value).clamp(min, max).wrapping_shl(shift);
            }
        } else if shift > 0 {
            for value in &mut self.buffer {
                *value = value.wrapping_shl(shift);
            }
        }
    }
}

/// Reconstitue un flottant IEEE à partir de la mantisse décodée et des bits complémentaires.
fn float_value(value: i32, info: FloatInfo, extra: Option<&mut ExtraBits>) -> f32 {
    let mut sign = 0u32;
    let mut exponent;
    let mut mantissa;
    match extra {
        None => {
            if value == 0 {
                return 0.0;
            }
            let mut magnitude = (value as u32).wrapping_shl(info.shift) as i32;
            if magnitude < 0 {
                magnitude = magnitude.wrapping_neg();
                sign = 1;
            }
            let mut magnitude = magnitude as u32;
            if magnitude >= 0x0100_0000 {
                magnitude = 0;
                exponent = 255;
            } else if info.max_exp > 0 {
                let (normalized, exp, shifted) = normalize(magnitude, info.max_exp);
                magnitude = normalized;
                exponent = exp;
                if shifted > 0 && info.flags & FLOAT_SHIFT_ONES != 0 {
                    magnitude |= (1 << shifted) - 1;
                }
            } else {
                exponent = info.max_exp;
            }
            mantissa = magnitude & 0x7F_FFFF;
        }
        Some(extra) => {
            if value == 0 {
                exponent = 0;
                mantissa = 0;
                if info.flags & FLOAT_ZEROS_SENT != 0 {
                    if extra.reader.read_bit() {
                        mantissa = extra.reader.read_bits(23);
                        if info.max_exp >= 25 {
                            exponent = extra.reader.read_bits(8) as i32;
                        }
                        sign = u32::from(extra.reader.read_bit());
                    } else if info.flags & FLOAT_NEG_ZEROS != 0 {
                        sign = u32::from(extra.reader.read_bit());
                    }
                }
            } else {
                let mut magnitude = (value as u32).wrapping_shl(info.shift) as i32;
                if magnitude < 0 {
                    magnitude = magnitude.wrapping_neg();
                    sign = 1;
                }
                let mut magnitude = magnitude as u32;
                if magnitude >= 0x0100_0000 {
                    magnitude = if extra.reader.read_bit() { extra.reader.read_bits(23) } else { 0 };
                    exponent = 255;
                } else if info.max_exp > 0 {
                    let (normalized, exp, shifted) = normalize(magnitude, info.max_exp);
                    magnitude = normalized;
                    exponent = exp;
                    if shifted > 0 {
                        if info.flags & FLOAT_SHIFT_ONES != 0
                            || (info.flags & FLOAT_SHIFT_SAME != 0 && extra.reader.read_bit())
                        {
                            magnitude |= (1 << shifted) - 1;
                        } else if info.flags & FLOAT_SHIFT_SENT != 0 {
                            magnitude |= extra.reader.read_bits(shifted) & ((1 << shifted) - 1);
                        }
                    }
                } else {
                    exponent = info.max_exp;
                }
                mantissa = magnitude & 0x7F_FFFF;
            }
            extra.crc = extra
                .crc
                .wrapping_mul(27)
                .wrapping_add(mantissa.wrapping_mul(9))
                .wrapping_add((exponent as u32).wrapping_mul(3))
                .wrapping_add(sign);
        }
    }
    f32::from_bits(sign << 31 | ((exponent as u32 & 0xFF) << 23) | mantissa)
}

/// Normalise la mantisse (bit 23 à 1) sans descendre sous l'exposant 0 : renvoie mantisse,
/// exposant et nombre de bits décalés.
fn normalize(magnitude: u32, max_exp: i32) -> (u32, i32, u32) {
    let mut shift = 23 - magnitude.checked_ilog2().unwrap_or(23) as i32;
    let mut exponent = max_exp;
    if exponent <= shift {
        exponent -= 1;
        shift = exponent;
    }
    exponent -= shift;
    let shift = shift.max(0) as u32;
    (magnitude << shift, exponent, shift)
}

/// Répartit les valeurs (entrelacées en stéréo) dans les plans ; un bloc faux stéréo est
/// recopié sur le second canal.
fn write_planes<T: Copy, U: Copy>(values: &[T], planes: &mut [Vec<U>], samples: usize, stereo_in: bool, convert: impl Fn(T) -> U) {
    match planes {
        [] => {}
        [plane] => {
            for (output, &value) in plane[..samples].iter_mut().zip(values) {
                *output = convert(value);
            }
        }
        [left, right, ..] => {
            if stereo_in {
                for ((l, r), frame) in left[..samples].iter_mut().zip(right[..samples].iter_mut()).zip(values.as_chunks::<2>().0) {
                    *l = convert(frame[0]);
                    *r = convert(frame[1]);
                }
            } else {
                for (output, &value) in left[..samples].iter_mut().zip(values) {
                    *output = convert(value);
                }
                right[..samples].copy_from_slice(&left[..samples]);
            }
        }
    }
}

