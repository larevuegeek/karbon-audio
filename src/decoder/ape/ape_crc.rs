//! CRC-32 des trames APE (celui de ZIP, voir `util::crc32`), calculé sur les échantillons
//! tels qu'ils seraient écrits dans le WAV d'origine.

pub(super) use crate::util::crc32::{crc_byte, crc_word};

/// Ajoute les échantillons de `planes[..][..frames]`, entrelacés, sur `bytes` octets chacun
/// (8 bits : non signés, comme en WAV).
pub(super) fn crc_samples(mut crc: u32, planes: &[Vec<i32>], frames: usize, bytes: usize) -> u32 {
    match (planes, bytes) {
        ([left, right], 2) => {
            for (&l, &r) in left[..frames].iter().zip(&right[..frames]) {
                crc = crc_word(crc, (l as u32 & 0xFFFF) | ((r as u32) << 16));
            }
        }
        ([mono], 2) => {
            for &sample in &mono[..frames] {
                crc = crc_byte(crc_byte(crc, sample as u8), (sample >> 8) as u8);
            }
        }
        _ => {
            for index in 0..frames {
                for plane in planes {
                    let sample = plane[index];
                    if bytes == 1 {
                        crc = crc_byte(crc, (sample + 128) as u8);
                    } else {
                        for shift in 0..bytes {
                            crc = crc_byte(crc, (sample >> (8 * shift)) as u8);
                        }
                    }
                }
            }
        }
    }
    crc
}
