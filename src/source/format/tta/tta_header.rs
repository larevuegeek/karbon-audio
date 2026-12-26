//! En-tête TTA (True Audio) : `TTA1`, format, canaux, bits, fréquence, durée et CRC-32 sur
//! 22 octets, puis la table des tailles de trames (et son CRC-32). Toutes les trames durent
//! `256 · fréquence / 245` échantillons, sauf la dernière. Un tag ID3v2 initial est sauté.

use crate::decoder::{invalid_data, unsupported};
use crate::tags::id3_detector::skip_id3_tag;
use std::io::{self, Read, Seek, SeekFrom};

pub(crate) const HEADER_LEN: usize = 22;
/// Format 1 : PCM entier ; format 2 : chiffré par mot de passe.
pub(crate) const FORMAT_SIMPLE: u16 = 1;
pub(crate) const FORMAT_ENCRYPTED: u16 = 2;

/// Au-delà, l'en-tête est abîmé : il ferait réserver des gigaoctets à chaque trame.
const MAX_CHANNELS: u16 = 16;
const MAX_SAMPLE_RATE: u32 = 1_536_000;

/// Caractéristiques du flux, communes au fichier natif et à Matroska.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TtaStream {
    pub channels: u16,
    /// 8, 16 ou 24.
    pub bits: u16,
    pub sample_rate: u32,
    pub total_samples: u64,
}

impl TtaStream {
    /// Échantillons par canal d'une trame pleine.
    pub(crate) fn frame_length(&self) -> u32 {
        (256 * u64::from(self.sample_rate) / 245) as u32
    }

    /// Durée de la dernière trame.
    pub(crate) fn last_frame_length(&self) -> u32 {
        let length = u64::from(self.frame_length());
        match self.total_samples % length {
            0 => length as u32,
            rest => rest as u32,
        }
    }

    pub(crate) fn frame_count(&self) -> u64 {
        self.total_samples.div_ceil(u64::from(self.frame_length()))
    }

    /// Contrôle commun : canaux, profondeur et fréquence décodables.
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.channels == 0 || self.sample_rate == 0 || self.frame_length() == 0 {
            return Err(invalid_data("En-tête TTA invalide"));
        }
        if self.channels > MAX_CHANNELS || self.sample_rate > MAX_SAMPLE_RATE {
            return Err(invalid_data("Canaux ou fréquence TTA invraisemblables"));
        }
        if !matches!(self.bits, 8 | 16 | 24) {
            return Err(unsupported("Profondeur TTA non prise en charge"));
        }
        Ok(())
    }
}

/// Trame de la table : position dans le fichier et taille (CRC-32 final compris).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TtaFrame {
    pub offset: u64,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TtaHeader {
    pub stream: TtaStream,
    pub frames: Vec<TtaFrame>,
    pub file_len: u64,
}

/// Champs de l'en-tête de 22 octets ; le format chiffré est refusé. Comme FFmpeg, un CRC
/// d'en-tête faux est toléré : les champs sont contrôlés un à un.
pub(crate) fn parse_header(bytes: &[u8]) -> io::Result<TtaStream> {
    let bytes = bytes.get(..HEADER_LEN).ok_or_else(|| invalid_data("En-tête TTA tronqué"))?;
    if &bytes[..4] != b"TTA1" {
        return Err(invalid_data("Signature TTA absente"));
    }
    let u16_at = |offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
    let u32_at = |offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    match u16_at(4) {
        FORMAT_SIMPLE => {}
        FORMAT_ENCRYPTED => return Err(unsupported("TTA chiffré par mot de passe non pris en charge")),
        _ => return Err(invalid_data("Format TTA inconnu")),
    }
    let stream = TtaStream {
        channels: u16_at(6),
        bits: u16_at(8),
        sample_rate: u32_at(10),
        total_samples: u64::from(u32_at(14)),
    };
    stream.validate()?;
    Ok(stream)
}

pub(crate) fn read_tta_header<R: Read + Seek>(source: &mut R) -> io::Result<TtaHeader> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut probe = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut probe)?;
    skip_id3_tag(source, &mut probe)?;
    let start = source.stream_position()? - probe.len() as u64;
    let mut header = [0u8; HEADER_LEN];
    source.seek(SeekFrom::Start(start))?;
    source.read_exact(&mut header)?;
    let stream = parse_header(&header)?;
    let count = stream.frame_count();
    // Table : une taille de 4 octets par trame, puis son CRC-32.
    let table_end = start + HEADER_LEN as u64 + 4 * count + 4;
    if table_end > file_len {
        return Err(invalid_data("Table des trames TTA tronquée"));
    }
    let mut table = vec![0u8; 4 * count as usize];
    source.read_exact(&mut table)?;
    let mut offset = table_end;
    let frames = table
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| {
            let size = u32::from_le_bytes(*bytes);
            let frame = TtaFrame { offset, size };
            offset += u64::from(size);
            frame
        })
        .collect();
    Ok(TtaHeader { stream, frames, file_len })
}
