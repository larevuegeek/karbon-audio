//! Trames WavPack d'un conteneur (Matroska `A_WAVPACK4`) : l'en-tête des blocs y est réduit.
//! Une trame porte la durée (4 octets), puis pour chaque bloc ses drapeaux, sa somme de
//! contrôle et, s'il y a plusieurs blocs, la taille de ses sous-blocs ; la version vient de
//! la configuration de la piste. Les en-têtes complets sont reconstitués avant décodage.
//! Un bloc illisible est rendu muet pour préserver la durée de la piste.

use super::wavpack_frame_decoder::FrameDecoder;
use crate::decoder::{AudioBlock, AudioSpec, PacketDecoder, invalid_data};
use crate::source::format::wavpack::{BLOCK_HEADER_LEN, BlockHeader, FINAL_BLOCK, INITIAL_BLOCK, MAX_BLOCK_SAMPLES, stream_info};
use std::io;

pub(crate) struct WavPackPacketDecoder {
    version: u16,
    frame: FrameDecoder,
}

/// Blocs d'une trame Matroska.
fn split_packet(version: u16, packet: &[u8]) -> io::Result<Vec<(BlockHeader, &[u8])>> {
    let invalid = || invalid_data("Trame WavPack Matroska invalide");
    let (samples, mut rest) = packet.split_at_checked(4).ok_or_else(invalid)?;
    let block_samples = u32::from_le_bytes(samples.try_into().unwrap());
    if block_samples >= MAX_BLOCK_SAMPLES {
        return Err(invalid());
    }
    let mut blocks = Vec::new();
    while rest.len() >= 8 {
        let flags = u32::from_le_bytes(rest[..4].try_into().unwrap());
        let crc = u32::from_le_bytes(rest[4..8].try_into().unwrap());
        rest = &rest[8..];
        // Bloc unique (premier et dernier) : ses sous-blocs occupent le reste de la trame.
        let single = flags & (INITIAL_BLOCK | FINAL_BLOCK) == INITIAL_BLOCK | FINAL_BLOCK;
        let size = if single {
            rest.len()
        } else {
            let (size, tail) = rest.split_at_checked(4).ok_or_else(invalid)?;
            rest = tail;
            u32::from_le_bytes(size.try_into().unwrap()) as usize
        };
        let (data, tail) = rest.split_at_checked(size).ok_or_else(invalid)?;
        rest = tail;
        let header = BlockHeader {
            len: (BLOCK_HEADER_LEN + size) as u32,
            version,
            total_samples: None,
            block_index: 0,
            block_samples,
            flags,
            crc,
        };
        blocks.push((header, data));
    }
    if blocks.is_empty() {
        return Err(invalid());
    }
    Ok(blocks)
}

impl WavPackPacketDecoder {
    /// Caractéristiques du flux d'après la première trame ; `sample_rate` de la piste à
    /// défaut de fréquence dans les blocs.
    pub(crate) fn new(version: u16, first_packet: &[u8], sample_rate: u32) -> io::Result<Self> {
        let blocks = split_packet(version, first_packet)?;
        let fallback = (sample_rate > 0).then_some(sample_rate);
        let info = stream_info(&blocks, fallback).ok_or_else(|| invalid_data("Caractéristiques WavPack Matroska invalides"))?;
        Ok(Self { version, frame: FrameDecoder::new(&info) })
    }
}

impl PacketDecoder for WavPackPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let blocks = split_packet(self.version, packet)?;
        let outcome = self.frame.decode(blocks.into_iter());
        Ok(AudioBlock { spec: self.frame.spec(), frames: outcome.frames, planes: self.frame.planes() })
    }

    /// Chaque bloc se décode seul : aucun état à oublier.
    fn reset(&mut self) {}
}
