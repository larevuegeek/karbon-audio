//! Flux de couches I et II synthétiques : syntaxe valide, contenu aléatoire (allocations,
//! facteurs d'échelle, échantillons), pour toutes les versions, tous les modes et les tables
//! d'allocation. Décodés par notre décodeur et, si la comparaison est compilée, par Symphonia.

use super::*;
use crate::decoder::mpeg_audio::MpegAudioDecoder;
use crate::decoder::{AudioDecoder, DecoderOptions};
use std::io::Cursor;

struct Random(u32);

impl Random {
    fn next(&mut self, bound: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((u64::from(self.0 >> 4) * u64::from(bound)) >> 28) as u32
    }
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn put(&mut self, value: u32, count: u32) {
        for shift in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            let bit = ((value >> shift) & 1) as u8;
            let last = self.bytes.len() - 1;
            self.bytes[last] |= bit << (7 - self.bits % 8);
            self.bits += 1;
        }
    }
}

/// En-tête aléatoire valide du layer et de la version demandés.
fn random_header(random: &mut Random, version_bits: u32, layer_bits: u32) -> (u32, FrameHeader) {
    loop {
        let word = 0xFFE0_0000
            | (version_bits << 19)
            | (layer_bits << 17)
            | random.next(2) << 16
            | (1 + random.next(14)) << 12
            | random.next(3) << 10
            | random.next(2) << 9
            | random.next(256);
        if let Some(header) = FrameHeader::parse(word) {
            return (word, header);
        }
    }
}

fn joint_bound(header: &FrameHeader, limit: usize) -> usize {
    if header.mode == ChannelMode::JointStereo {
        (4 * (usize::from(header.mode_extension) + 1)).min(limit)
    } else {
        limit
    }
}

/// Trame de couche II : allocations réduites jusqu'à tenir dans la trame.
fn layer2_frame(random: &mut Random, version_bits: u32) -> Vec<u8> {
    let (word, header) = random_header(random, version_bits, 2);
    let table = allocation_table(&header);
    let channels = header.channels();
    let bound = joint_bound(&header, table.sblimit);
    let mut allocation = [[0u8; 32]; 2];
    let mut scfsi = [[0u8; 32]; 2];
    for sb in 0..table.sblimit {
        let levels = 1u32 << table.nbal[sb];
        for channel in 0..channels {
            allocation[channel][sb] = random.next(levels) as u8;
            scfsi[channel][sb] = random.next(4) as u8;
        }
        if sb >= bound {
            allocation[1][sb] = allocation[0][sb];
        }
    }
    let class = |sb: usize, value: u8| &CLASSES[usize::from(table.classes[sb][usize::from(value)])];
    let bits_needed = |allocation: &[[u8; 32]; 2]| {
        let mut bits = 0usize;
        for sb in 0..table.sblimit {
            let nbal = usize::from(table.nbal[sb]);
            bits += if sb < bound { channels * nbal } else { nbal };
            for channel in 0..channels {
                if allocation[channel][sb] != 0 {
                    bits += 2 + 6 * [3, 2, 1, 2][usize::from(scfsi[channel][sb])];
                    if sb < bound || channel == 0 {
                        let class = class(sb, allocation[channel][sb]);
                        let per_triplet = if class.grouped { class.bits } else { 3 * class.bits };
                        bits += 12 * per_triplet as usize;
                    }
                }
            }
        }
        bits
    };
    let budget = (header.frame_len - header.header_len()) * 8;
    while bits_needed(&allocation) > budget {
        // Allocation la plus haute retirée en premier.
        let Some(sb) = (0..table.sblimit).rev().find(|&sb| allocation[0][sb] != 0 || allocation[1][sb] != 0) else {
            break;
        };
        allocation[0][sb] = 0;
        allocation[1][sb] = 0;
    }

    let mut writer = BitWriter::default();
    writer.put(word, 32);
    if header.has_crc {
        writer.put(random.next(1 << 16), 16);
    }
    for sb in 0..table.sblimit {
        let nbal = u32::from(table.nbal[sb]);
        let written = if sb < bound { channels } else { 1 };
        for channel in 0..written {
            writer.put(u32::from(allocation[channel][sb]), nbal);
        }
    }
    for sb in 0..table.sblimit {
        for channel in 0..channels {
            if allocation[channel][sb] != 0 {
                writer.put(u32::from(scfsi[channel][sb]), 2);
            }
        }
    }
    for sb in 0..table.sblimit {
        for channel in 0..channels {
            if allocation[channel][sb] != 0 {
                for _ in 0..[3, 2, 1, 2][usize::from(scfsi[channel][sb])] {
                    writer.put(random.next(63), 6);
                }
            }
        }
    }
    for _ in 0..12 {
        for sb in 0..table.sblimit {
            let written = if sb < bound { channels } else { 1 };
            for channel in 0..written {
                let value = allocation[channel][sb];
                if value == 0 {
                    continue;
                }
                let class = class(sb, value);
                if class.grouped {
                    writer.put(random.next(class.levels.pow(3)), class.bits);
                } else {
                    for _ in 0..3 {
                        writer.put(random.next((1 << class.bits) - 1), class.bits);
                    }
                }
            }
        }
    }
    let mut bytes = writer.bytes;
    bytes.resize(header.frame_len, 0);
    bytes
}

/// Trame de couche I : allocations réduites jusqu'à tenir dans la trame.
fn layer1_frame(random: &mut Random, version_bits: u32) -> Vec<u8> {
    let (word, header) = random_header(random, version_bits, 3);
    let channels = header.channels();
    let bound = joint_bound(&header, 32);
    let mut allocation = [[0u32; 32]; 2];
    for sb in 0..32 {
        for channel in 0..channels {
            allocation[channel][sb] = random.next(15);
        }
        if sb >= bound {
            allocation[1][sb] = allocation[0][sb];
        }
    }
    let bits_needed = |allocation: &[[u32; 32]; 2]| {
        let mut bits = 4 * (bound * channels + (32 - bound));
        for sb in 0..32 {
            for channel in 0..channels {
                if allocation[channel][sb] != 0 {
                    bits += 6;
                    if sb < bound || channel == 0 {
                        bits += 12 * (allocation[channel][sb] as usize + 1);
                    }
                }
            }
        }
        bits
    };
    let budget = (header.frame_len - header.header_len()) * 8;
    while bits_needed(&allocation) > budget {
        let Some(sb) = (0..32).rev().find(|&sb| allocation[0][sb] != 0 || allocation[1][sb] != 0) else {
            break;
        };
        allocation[0][sb] = 0;
        allocation[1][sb] = 0;
    }

    let mut writer = BitWriter::default();
    writer.put(word, 32);
    if header.has_crc {
        writer.put(random.next(1 << 16), 16);
    }
    for sb in 0..32 {
        let written = if sb < bound { channels } else { 1 };
        for channel in 0..written {
            writer.put(allocation[channel][sb], 4);
        }
    }
    for sb in 0..32 {
        for channel in 0..channels {
            if allocation[channel][sb] != 0 {
                writer.put(random.next(63), 6);
            }
        }
    }
    for _ in 0..12 {
        for sb in 0..32 {
            let written = if sb < bound { channels } else { 1 };
            for channel in 0..written {
                if allocation[channel][sb] != 0 {
                    let bits = allocation[channel][sb] + 1;
                    writer.put(random.next((1 << bits) - 1), bits);
                }
            }
        }
    }
    let mut bytes = writer.bytes;
    bytes.resize(header.frame_len, 0);
    bytes
}

/// Flux de `frames` trames de même version, fréquence et nombre de canaux.
fn stream(seed: u32, layer: u8, version_bits: u32, frames: usize) -> Vec<u8> {
    let mut random = Random(seed);
    let mut first: Option<FrameHeader> = None;
    let mut bytes = Vec::new();
    let mut count = 0;
    while count < frames {
        let frame = if layer == 1 {
            layer1_frame(&mut random, version_bits)
        } else {
            layer2_frame(&mut random, version_bits)
        };
        let Some(header) = FrameHeader::parse(u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]])) else {
            continue;
        };
        if first.is_some_and(|reference| !reference.is_similar(&header)) {
            continue;
        }
        first.get_or_insert(header);
        bytes.extend_from_slice(&frame);
        count += 1;
    }
    bytes
}

fn decode_ours(bytes: &[u8]) -> (usize, Vec<f32>) {
    let mut decoder = MpegAudioDecoder::from_source(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions { gapless: false }).unwrap();
    let channels = usize::from(decoder.spec().channels);
    let mut interleaved = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        for frame in 0..block.frames {
            for channel in 0..channels {
                interleaved.push(block.float_plane(channel).unwrap()[frame]);
            }
        }
    }
    (channels, interleaved)
}

#[test]
fn synthetic_streams_decode_to_bounded_audio() {
    for layer in [1u8, 2] {
        for version_bits in [3u32, 2, 0] {
            let bytes = stream(17 + u32::from(layer) * 7 + version_bits, layer, version_bits, 40);
            let (_, samples) = decode_ours(&bytes);
            assert!(!samples.is_empty(), "couche {layer}, version {version_bits}");
            // 32 sous-bandes d'amplitude au plus 2 (facteur d'échelle maximal) : sortie bornée.
            assert!(samples.iter().all(|value| value.is_finite() && value.abs() < 64.0));
        }
    }
}

#[cfg(feature = "compare-symphonia")]
#[test]
fn synthetic_streams_match_symphonia() {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    for layer in [1u8, 2] {
        for version_bits in [3u32, 2, 0] {
            for seed in 0..6 {
                let bytes = stream(1000 * seed + 31 * u32::from(layer) + version_bits, layer, version_bits, 60);
                let (_, ours) = decode_ours(&bytes);
                let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
                let mut format = symphonia::default::get_probe()
                    .probe(&Hint::new(), source, FormatOptions::default(), MetadataOptions::default())
                    .unwrap();
                let track = format.default_track(TrackType::Audio).unwrap();
                let parameters = track.codec_params.as_ref().unwrap().audio().unwrap().clone();
                let mut decoder = symphonia::default::get_codecs()
                    .make_audio_decoder(&parameters, &AudioDecoderOptions::default().gapless(false))
                    .unwrap();
                let mut theirs = Vec::new();
                let mut buffer: Vec<f32> = Vec::new();
                while let Ok(Some(packet)) = format.next_packet() {
                    if let Ok(decoded) = decoder.decode(&packet) {
                        decoded.copy_to_vec_interleaved(&mut buffer);
                        theirs.extend_from_slice(&buffer);
                    }
                }
                assert_eq!(ours.len(), theirs.len(), "couche {layer}, version {version_bits}, graine {seed}");
                let (mut signal, mut error) = (0f64, 0f64);
                for (&a, &b) in ours.iter().zip(&theirs) {
                    signal += f64::from(b) * f64::from(b);
                    error += (f64::from(a) - f64::from(b)).powi(2);
                }
                let snr = if error == 0.0 { f64::INFINITY } else { 10.0 * (signal / error).log10() };
                assert!(snr >= 120.0, "couche {layer}, version {version_bits}, graine {seed} : {snr:.1} dB");
            }
        }
    }
}
