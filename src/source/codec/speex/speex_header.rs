//! En-tête Speex (premier paquet d'un flux Ogg, 80 octets) : signature `Speex   `, version,
//! puis des entiers 32 bits petit-boutistes : fréquence, mode (0 : bande étroite, 1 : large,
//! 2 : ultra-large), version du flux de bits, canaux, débit, taille de trame, VBR, trames par
//! paquet et nombre d'en-têtes supplémentaires.

use super::super::AudioCodec;
use crate::decoder::{invalid_data, unsupported};
use std::io;

const HEADER_LEN: usize = 80;
/// Version du flux de bits de tous les modes de Speex 1.x.
const BITSTREAM_VERSION: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpeexHeader {
    pub rate: u32,
    pub mode: u32,
    pub channels: u16,
    pub frames_per_packet: u32,
    pub extra_headers: u32,
}

impl SpeexHeader {
    pub(crate) fn parse(packet: &[u8]) -> io::Result<Self> {
        if !packet.starts_with(b"Speex   ") {
            return Err(invalid_data("En-tête Speex absent"));
        }
        if packet.len() < HEADER_LEN {
            return Err(invalid_data("En-tête Speex tronqué"));
        }
        let field = |index: usize| u32::from_le_bytes(packet[28 + 4 * index..32 + 4 * index].try_into().unwrap());
        let (rate, mode, bitstream, channels) = (field(2), field(3), field(4), field(5));
        let (frames_per_packet, extra_headers) = (field(9), field(10));
        if mode > 2 {
            return Err(unsupported("Mode Speex inconnu"));
        }
        if bitstream != BITSTREAM_VERSION {
            return Err(unsupported("Version du flux Speex non prise en charge"));
        }
        if !(1..=2).contains(&channels) {
            return Err(invalid_data("Nombre de canaux Speex invalide"));
        }
        Ok(Self {
            rate: if rate == 0 { 8000 << mode } else { rate },
            mode,
            channels: channels as u16,
            // Zéro : une trame par paquet (comme speexdec).
            frames_per_packet: frames_per_packet.clamp(1, 255),
            extra_headers: extra_headers.min(255),
        })
    }

    /// Échantillons par trame et par canal.
    pub(crate) fn frame_size(&self) -> usize {
        160 << self.mode
    }
}

/// Paquet d'identification Ogg déjà reconnu par sa signature.
pub(crate) fn identify_ogg_speex(packet: &[u8]) -> io::Result<AudioCodec> {
    SpeexHeader::parse(packet).map(|_| AudioCodec::Speex)
}
