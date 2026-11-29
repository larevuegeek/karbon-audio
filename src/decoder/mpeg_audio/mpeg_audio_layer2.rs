//! Couche II (MP2) : 36 échantillons par sous-bande en 12 triplets, tables d'allocation selon
//! le débit par canal et la fréquence, regroupement de trois valeurs dans un seul code pour les
//! classes à 3, 5 et 9 niveaux, jusqu'à trois facteurs d'échelle par sous-bande (scfsi).

use super::mpeg_audio_header::{ChannelMode, FrameHeader};
use super::mpeg_audio_layer1::SCALEFACTORS;
use super::mpeg_audio_layer2_tables::{ALLOCATION_TABLES, AllocationTable};
use super::mpeg_audio_synthesis::SynthesisFilter;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Classe de quantification (tableau B.4) : niveaux, bits du code, regroupement, C et D.
struct QuantClass {
    levels: u32,
    bits: u32,
    grouped: bool,
    c: f32,
    d: f32,
}

const fn class(levels: u32, bits: u32, grouped: bool, c: f32, d: f32) -> QuantClass {
    QuantClass {
        levels,
        bits,
        grouped,
        c,
        d,
    }
}

const CLASSES: [QuantClass; 17] = [
    class(3, 5, true, 1.33333333333, 0.500000000),
    class(5, 7, true, 1.60000000000, 0.500000000),
    class(7, 3, false, 1.14285714286, 0.250000000),
    class(9, 10, true, 1.77777777777, 0.500000000),
    class(15, 4, false, 1.06666666666, 0.125000000),
    class(31, 5, false, 1.03225806452, 0.062500000),
    class(63, 6, false, 1.01587301587, 0.031250000),
    class(127, 7, false, 1.00787401575, 0.015625000),
    class(255, 8, false, 1.00392156863, 0.007812500),
    class(511, 9, false, 1.00195694716, 0.003906250),
    class(1023, 10, false, 1.00097751711, 0.001953125),
    class(2047, 11, false, 1.00048851979, 0.0009765625),
    class(4095, 12, false, 1.00024420024, 0.00048828125),
    class(8191, 13, false, 1.00012208522, 0.00024414063),
    class(16383, 14, false, 1.00006103888, 0.00012207031),
    class(32767, 15, false, 1.00003051851, 0.00006103516),
    class(65535, 16, false, 1.00001525902, 0.00003051758),
];

/// Table d'allocation : B.2a à B.2d selon le débit par canal (MPEG-1), B.1 de 13818-3 sinon.
fn allocation_table(header: &FrameHeader) -> &'static AllocationTable {
    let index = if header.is_mpeg1() {
        let per_channel = header.bitrate / header.channels() as u32;
        if per_channel <= 48_000 {
            if header.sample_rate == 32_000 { 3 } else { 2 }
        } else if per_channel <= 80_000 {
            0
        } else {
            usize::from(header.sample_rate != 48_000)
        }
    } else {
        4
    };
    &ALLOCATION_TABLES[index]
}

/// Lit un triplet et le requantifie : C · (s + D), s étant la valeur au bit de poids fort
/// inversé, ramenée dans [−1, 1[.
fn read_triplet(reader: &mut BitReader<'_>, class: &QuantClass) -> io::Result<[f32; 3]> {
    let mut raw = [0u32; 3];
    let bits = if class.grouped {
        let mut code = reader.read_bits(class.bits)?;
        for value in &mut raw {
            *value = code % class.levels;
            code /= class.levels;
        }
        class.levels.next_power_of_two().trailing_zeros()
    } else {
        for value in &mut raw {
            *value = reader.read_bits(class.bits)?;
        }
        class.bits
    };
    let divisor = (1u32 << (bits - 1)) as f32;
    Ok(raw.map(|value| {
        let inverted = value ^ (1 << (bits - 1));
        let signed = ((inverted << (32 - bits)) as i32) >> (32 - bits);
        class.c * (signed as f32 / divisor + class.d)
    }))
}

pub(super) fn decode_layer2(
    frame: &[u8],
    header: &FrameHeader,
    synthesis: &mut [SynthesisFilter; 2],
    planes: &mut [Vec<f32>],
    samples: &mut [[f32; 1152]; 2],
) -> io::Result<()> {
    let body = frame
        .get(header.header_len()..)
        .ok_or_else(|| invalid_data("Trame MPEG trop courte"))?;
    let mut reader = BitReader::new(body);
    let channels = header.channels();
    let table = allocation_table(header);
    let sblimit = table.sblimit;
    let bound = if header.mode == ChannelMode::JointStereo {
        4 * (usize::from(header.mode_extension) + 1)
    } else {
        32
    }
    .min(sblimit);

    let mut allocation = [[0u8; 32]; 2];
    for sb in 0..sblimit {
        let nbal = u32::from(table.nbal[sb]);
        if sb < bound {
            for channel in 0..channels {
                allocation[channel][sb] = reader.read_bits(nbal)? as u8;
            }
        } else {
            let value = reader.read_bits(nbal)? as u8;
            allocation[0][sb] = value;
            allocation[1][sb] = value;
        }
    }

    let mut scfsi = [[0u8; 32]; 2];
    for sb in 0..sblimit {
        for channel in 0..channels {
            if allocation[channel][sb] != 0 {
                scfsi[channel][sb] = reader.read_bits(2)? as u8;
            }
        }
    }
    let mut indices = [[[0u8; 32]; 3]; 2];
    for sb in 0..sblimit {
        for channel in 0..channels {
            if allocation[channel][sb] == 0 {
                continue;
            }
            let first = reader.read_bits(6)? as u8;
            let parts = match scfsi[channel][sb] {
                0 => [
                    first,
                    reader.read_bits(6)? as u8,
                    reader.read_bits(6)? as u8,
                ],
                1 => [first, first, reader.read_bits(6)? as u8],
                2 => [first, first, first],
                _ => {
                    let second = reader.read_bits(6)? as u8;
                    [first, second, second]
                }
            };
            for part in 0..3 {
                indices[channel][part][sb] = parts[part];
            }
        }
    }

    let class_of = |sb: usize, value: u8| -> io::Result<&'static QuantClass> {
        match table.classes[sb][usize::from(value)] {
            255 => Err(invalid_data("Allocation de couche II invalide")),
            class => Ok(&CLASSES[usize::from(class)]),
        }
    };
    let scalefactors: &[f32; 64] = &SCALEFACTORS;
    for plane in samples[..channels].iter_mut() {
        plane.fill(0.0);
    }
    for triplet in 0..12 {
        let part = triplet / 4;
        for sb in 0..sblimit {
            if sb < bound {
                for channel in 0..channels {
                    let value = allocation[channel][sb];
                    if value != 0 {
                        let values = read_triplet(&mut reader, class_of(sb, value)?)?;
                        let scale = scalefactors[usize::from(indices[channel][part][sb])];
                        let base = 32 * 3 * triplet + sb;
                        for (i, value) in values.iter().enumerate() {
                            samples[channel][base + 32 * i] = scale * value;
                        }
                    }
                }
            } else {
                let value = allocation[0][sb];
                if value != 0 {
                    let values = read_triplet(&mut reader, class_of(sb, value)?)?;
                    for channel in 0..channels {
                        let scale = scalefactors[usize::from(indices[channel][part][sb])];
                        let base = 32 * 3 * triplet + sb;
                        for (i, value) in values.iter().enumerate() {
                            samples[channel][base + 32 * i] = scale * value;
                        }
                    }
                }
            }
        }
    }

    for channel in 0..channels {
        synthesis[channel].synthesize(&samples[channel][..], 36, &mut planes[channel][..1152]);
    }
    Ok(())
}

#[cfg(test)]
#[path = "mpeg_audio_layer2_tests.rs"]
mod tests;
