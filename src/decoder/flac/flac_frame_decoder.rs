//! Décodage d'une trame FLAC complète vers des tampons planaires `i32`.
//! Indépendant du conteneur : sert au FLAC natif comme aux paquets Ogg FLAC.

use super::flac_crc::crc16;
use super::flac_frame::{ChannelAssignment, FrameHeader, parse_frame_header};
use super::flac_subframe::decode_subframe;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat, invalid_data};
use crate::source::codec::flac::FlacStreamInfo;
use std::io;

pub(crate) struct FlacFrameDecoder {
    spec: AudioSpec,
    bits: u8,
    planes: Vec<Vec<i32>>,
    /// Canal side d'un flux 32 bits : 33 bits nécessaires.
    wide_side: Vec<i64>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DecodedFrame {
    pub header: FrameHeader,
    /// Octets consommés, CRC-16 compris.
    pub length: usize,
}

impl FlacFrameDecoder {
    pub(crate) fn new(info: &FlacStreamInfo) -> Self {
        let block = usize::from(info.max_block_size);
        Self {
            spec: AudioSpec {
                sample_rate: info.sample_rate,
                channels: u16::from(info.channels),
                format: SampleFormat::Int {
                    bits: info.bits_per_sample,
                },
            },
            bits: info.bits_per_sample,
            planes: (0..info.channels).map(|_| vec![0; block]).collect(),
            wide_side: Vec::new(),
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    pub(crate) fn block(&self, frames: usize) -> AudioBlock<'_> {
        AudioBlock {
            spec: self.spec,
            frames,
            planes: AudioPlanes::Int(&self.planes),
        }
    }

    /// Décale le début du dernier bloc décodé de `skip` échantillons (après un déplacement).
    pub(crate) fn discard_front(&mut self, skip: usize, frames: usize) {
        for plane in &mut self.planes {
            plane.copy_within(skip..frames, 0);
        }
    }

    /// Décode la trame placée au début de `bytes`. `UnexpectedEof` signale une trame incomplète.
    pub(crate) fn decode(&mut self, bytes: &[u8]) -> io::Result<DecodedFrame> {
        let header = parse_frame_header(bytes)?;
        let bits = header.bits_per_sample.unwrap_or(self.bits);
        if bits != self.bits {
            return Err(invalid_data("Profondeur de trame FLAC différente du flux"));
        }
        if header.sample_rate.is_some_and(|rate| rate != self.spec.sample_rate) {
            return Err(invalid_data("Fréquence de trame FLAC différente du flux"));
        }
        if header.channels.channels() != self.spec.channels {
            return Err(invalid_data("Nombre de canaux de trame FLAC différent du flux"));
        }
        let block_size = header.block_size as usize;
        for plane in &mut self.planes {
            if plane.len() < block_size {
                plane.resize(block_size, 0);
            }
        }

        let bits = u32::from(bits);
        let mut reader = BitReader::new(&bytes[header.length..]);
        let side_channel = match header.channels {
            ChannelAssignment::Independent(_) => None,
            ChannelAssignment::LeftSide | ChannelAssignment::MidSide => Some(1),
            ChannelAssignment::SideRight => Some(0),
        };
        let mut wide = false;
        for (channel, plane) in self.planes.iter_mut().enumerate() {
            let side = side_channel == Some(channel);
            let channel_bits = bits + u32::from(side);
            if channel_bits > 32 {
                self.wide_side.resize(block_size, 0);
                decode_subframe(&mut reader, channel_bits, &mut self.wide_side[..])?;
                wide = true;
            } else {
                decode_subframe(&mut reader, channel_bits, &mut plane[..block_size])?;
            }
        }
        reader.align_to_byte();
        let crc_position = header.length + reader.position() / 8;
        let expected = reader.read_bits(16)? as u16;
        if crc16(&bytes[..crc_position]) != expected {
            return Err(invalid_data("CRC-16 de trame FLAC incorrect"));
        }

        self.decorrelate(header.channels, block_size, wide);
        Ok(DecodedFrame {
            header,
            length: crc_position + 2,
        })
    }

    fn decorrelate(&mut self, channels: ChannelAssignment, block_size: usize, wide: bool) {
        let (first, second) = match self.planes.split_first_mut() {
            Some((first, rest)) if !rest.is_empty() => (first, &mut rest[0]),
            _ => return,
        };
        let first = &mut first[..block_size];
        let second = &mut second[..block_size];
        if wide {
            // Flux 32 bits : le canal side est dans `wide_side`, l'autre dans son plan.
            let side = &self.wide_side[..block_size];
            match channels {
                ChannelAssignment::LeftSide => {
                    for (index, right) in second.iter_mut().enumerate() {
                        *right = (i64::from(first[index]) - side[index]) as i32;
                    }
                }
                ChannelAssignment::SideRight => {
                    for (index, left) in first.iter_mut().enumerate() {
                        *left = (side[index] + i64::from(second[index])) as i32;
                    }
                }
                ChannelAssignment::MidSide => {
                    for index in 0..block_size {
                        let mid = (i64::from(first[index]) << 1) | (side[index] & 1);
                        first[index] = ((mid + side[index]) >> 1) as i32;
                        second[index] = ((mid - side[index]) >> 1) as i32;
                    }
                }
                ChannelAssignment::Independent(_) => {}
            }
            return;
        }
        // Soustractions et additions modulaires exactes : le résultat tient dans 32 bits.
        match channels {
            ChannelAssignment::LeftSide => {
                // Le second plan contient side ; il devient right = left - side.
                for (side, &left) in second.iter_mut().zip(first.iter()) {
                    *side = left.wrapping_sub(*side);
                }
            }
            ChannelAssignment::SideRight => {
                for (left, &right) in first.iter_mut().zip(second.iter()) {
                    *left = left.wrapping_add(right);
                }
            }
            ChannelAssignment::MidSide if self.bits <= 30 => {
                for (mid, side) in first.iter_mut().zip(second.iter_mut()) {
                    let doubled = (*mid << 1) | (*side & 1);
                    let side_value = *side;
                    *mid = (doubled + side_value) >> 1;
                    *side = (doubled - side_value) >> 1;
                }
            }
            ChannelAssignment::MidSide => {
                for (mid, side) in first.iter_mut().zip(second.iter_mut()) {
                    let doubled = (i64::from(*mid) << 1) | i64::from(*side & 1);
                    let side_value = i64::from(*side);
                    *mid = ((doubled + side_value) >> 1) as i32;
                    *side = ((doubled - side_value) >> 1) as i32;
                }
            }
            ChannelAssignment::Independent(_) => {}
        }
    }
}
