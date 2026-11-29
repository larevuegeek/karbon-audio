//! Couche I (MP1) : 12 échantillons par sous-bande, allocation de 0 à 15 bits, un facteur
//! d'échelle par sous-bande (ISO/IEC 11172-3 § 2.4.1.5 et 2.4.3.2).

use super::mpeg_audio_header::{ChannelMode, FrameHeader};
use super::mpeg_audio_synthesis::SynthesisFilter;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;
use std::sync::LazyLock;

/// Facteurs d'échelle des couches I et II : 2^(1 − i/3) (tableau B.1). L'indice 63, absent
/// de la norme mais présent dans certains fichiers, vaut 0.
pub(super) static SCALEFACTORS: LazyLock<[f32; 64]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        if index == 63 {
            0.0
        } else {
            2f64.powf(1.0 - index as f64 / 3.0) as f32
        }
    })
});

/// Requantification d'un échantillon de nb bits : 2^nb / (2^nb − 1) · 2^(1 − nb) · (s + 1),
/// où s est la valeur au bit de poids fort inversé, signée.
static FACTORS: LazyLock<[f32; 16]> = LazyLock::new(|| {
    std::array::from_fn(|bits| {
        if bits < 2 {
            0.0
        } else {
            let levels = (1u32 << bits) as f32;
            let half = (1u32 << (bits - 1)) as f32;
            (levels / (levels - 1.0)) * half.recip()
        }
    })
});

#[inline(always)]
fn dequantize(bits: u32, raw: u32) -> f32 {
    let inverted = raw ^ (1 << (bits - 1));
    let signed = ((inverted << (32 - bits)) as i32) >> (32 - bits);
    FACTORS[bits as usize] * (signed + 1) as f32
}

pub(super) fn decode_layer1(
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
    let bound = if header.mode == ChannelMode::JointStereo {
        4 * (usize::from(header.mode_extension) + 1)
    } else {
        32
    };

    let mut allocation = [[0u32; 32]; 2];
    for sb in 0..32 {
        let shared = sb >= bound;
        for channel in 0..channels {
            if shared && channel > 0 {
                allocation[channel][sb] = allocation[0][sb];
                continue;
            }
            let bits = reader.read_bits(4)?;
            if bits == 15 {
                return Err(invalid_data("Allocation de couche I invalide"));
            }
            allocation[channel][sb] = if bits == 0 { 0 } else { bits + 1 };
        }
    }

    let scalefactors: &[f32; 64] = &SCALEFACTORS;
    let mut scales = [[0f32; 32]; 2];
    for sb in 0..32 {
        for channel in 0..channels {
            if allocation[channel][sb] != 0 {
                scales[channel][sb] = scalefactors[reader.read_bits(6)? as usize];
            }
        }
    }

    for plane in samples[..channels].iter_mut() {
        plane[..384].fill(0.0);
    }
    for s in 0..12 {
        for sb in 0..32 {
            if sb < bound {
                for channel in 0..channels {
                    let bits = allocation[channel][sb];
                    if bits != 0 {
                        let value = dequantize(bits, reader.read_bits(bits)?);
                        samples[channel][32 * s + sb] = scales[channel][sb] * value;
                    }
                }
            } else {
                let bits = allocation[0][sb];
                if bits != 0 {
                    let value = dequantize(bits, reader.read_bits(bits)?);
                    for channel in 0..channels {
                        samples[channel][32 * s + sb] = scales[channel][sb] * value;
                    }
                }
            }
        }
    }

    for channel in 0..channels {
        synthesis[channel].synthesize(&samples[channel][..384], 12, &mut planes[channel][..384]);
    }
    Ok(())
}
