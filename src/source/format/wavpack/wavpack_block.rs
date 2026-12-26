//! Bloc WavPack : en-tête de 32 octets `wvpk`, puis sous-blocs de métadonnées (termes de
//! décorrélation, poids, médianes, flux de bits…). Un bloc porte un ou deux canaux ; les
//! blocs d'une même trame (du drapeau `INITIAL` au drapeau `FINAL`) portent tous les canaux.

/// Longueur de l'en-tête d'un bloc.
pub(crate) const BLOCK_HEADER_LEN: usize = 32;
/// Plus grand bloc accepté (en-tête compris) : bien au-delà de ce qu'écrivent les encodeurs.
pub(crate) const MAX_BLOCK_LEN: u32 = 1 << 24;
/// Plus longue durée acceptée d'un bloc, comme libwavpack : au-delà, l'en-tête est abîmé.
pub(crate) const MAX_BLOCK_SAMPLES: u32 = 0x3_0000;

pub(crate) const BYTES_STORED: u32 = 0x3;
pub(crate) const MONO_FLAG: u32 = 0x4;
pub(crate) const HYBRID_FLAG: u32 = 0x8;
pub(crate) const JOINT_STEREO: u32 = 0x10;
pub(crate) const HYBRID_BITRATE: u32 = 0x200;
pub(crate) const HYBRID_BALANCE: u32 = 0x400;
pub(crate) const INITIAL_BLOCK: u32 = 0x800;
pub(crate) const FINAL_BLOCK: u32 = 0x1000;
pub(crate) const FLOAT_DATA: u32 = 0x80;
pub(crate) const INT32_DATA: u32 = 0x100;
pub(crate) const SHIFT_LSB: u32 = 13;
pub(crate) const SRATE_LSB: u32 = 23;
/// Bloc stéréo dont les deux canaux sont identiques : un seul est codé.
pub(crate) const FALSE_STEREO: u32 = 0x4000_0000;
pub(crate) const DSD_FLAG: u32 = 0x8000_0000;

pub(crate) const ID_DECORR_TERMS: u8 = 0x02;
pub(crate) const ID_DECORR_WEIGHTS: u8 = 0x03;
pub(crate) const ID_DECORR_SAMPLES: u8 = 0x04;
pub(crate) const ID_ENTROPY_VARS: u8 = 0x05;
pub(crate) const ID_HYBRID_PROFILE: u8 = 0x06;
pub(crate) const ID_FLOAT_INFO: u8 = 0x08;
pub(crate) const ID_INT32_INFO: u8 = 0x09;
pub(crate) const ID_WV_BITSTREAM: u8 = 0x0A;
/// Bits complémentaires des flottants et des entiers 32 bits (sans perte).
pub(crate) const ID_WVX_BITSTREAM: u8 = 0x0C;
pub(crate) const ID_CHANNEL_INFO: u8 = 0x0D;
pub(crate) const ID_DSD_BLOCK: u8 = 0x0E;
pub(crate) const ID_SAMPLE_RATE: u8 = 0x27;

/// Fréquences indexées par les bits 23 à 26 des drapeaux (15 : `ID_SAMPLE_RATE`).
const SAMPLE_RATES: [u32; 15] = [
    6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 192000,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockHeader {
    /// Taille totale du bloc, en-tête compris.
    pub len: u32,
    pub version: u16,
    /// Durée du flux annoncée par le bloc (`None` : inconnue).
    pub total_samples: Option<u64>,
    /// Position du premier échantillon du bloc dans le flux.
    pub block_index: u64,
    /// Échantillons par canal (octets par canal en DSD) ; 0 : bloc sans audio.
    pub block_samples: u32,
    pub flags: u32,
    pub crc: u32,
}

impl BlockHeader {
    /// En-tête valide en tête de `bytes`, ou `None`.
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.get(..BLOCK_HEADER_LEN)?;
        if &bytes[..4] != b"wvpk" {
            return None;
        }
        let word = |offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let size = word(4);
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        // La taille exclut l'identifiant et elle-même ; elle est toujours paire.
        if !(0x402..=0x410).contains(&version) || size < 24 || size % 2 == 1 || size > MAX_BLOCK_LEN - 8 {
            return None;
        }
        if word(20) >= MAX_BLOCK_SAMPLES {
            return None;
        }
        let total_low = word(12);
        // Durée sur 40 bits : chaque unité de l'octet haut vaut 2³² − 1 (−1 est réservé).
        let total_samples = (total_low != u32::MAX)
            .then(|| (u64::from(bytes[11]) << 32) - u64::from(bytes[11]) + u64::from(total_low));
        Some(Self {
            len: size + 8,
            version,
            total_samples,
            block_index: (u64::from(bytes[10]) << 32) | u64::from(word(16)),
            block_samples: word(20),
            flags: word(24),
            crc: word(28),
        })
    }

    pub(crate) fn is_initial(&self) -> bool {
        self.flags & INITIAL_BLOCK != 0
    }

    pub(crate) fn is_final(&self) -> bool {
        self.flags & FINAL_BLOCK != 0
    }

    pub(crate) fn is_dsd(&self) -> bool {
        self.flags & DSD_FLAG != 0
    }

    /// Canaux portés par le bloc (1 pour un bloc mono, 2 sinon, même en faux stéréo).
    pub(crate) fn channels(&self) -> u16 {
        if self.flags & MONO_FLAG != 0 { 1 } else { 2 }
    }

    /// Fréquence indexée par les drapeaux ; `None` : valeur dans `ID_SAMPLE_RATE`.
    pub(crate) fn indexed_sample_rate(&self) -> Option<u32> {
        SAMPLE_RATES.get(((self.flags >> SRATE_LSB) & 0xF) as usize).copied()
    }
}

/// Sous-blocs de métadonnées d'un bloc (après l'en-tête) : identifiant (sans les drapeaux
/// de taille) et contenu. S'arrête au premier sous-bloc incohérent.
pub(crate) fn sub_blocks(mut data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&id, rest) = data.split_first()?;
        let (words, rest) = if id & 0x80 != 0 {
            let size = rest.get(..3)?;
            (usize::from(size[0]) | usize::from(size[1]) << 8 | usize::from(size[2]) << 16, &rest[3..])
        } else {
            let (&size, rest) = rest.split_first()?;
            (usize::from(size), rest)
        };
        let padded = words * 2;
        if padded > rest.len() {
            data = &[];
            return None;
        }
        // Taille impaire : le dernier octet n'est qu'un remplissage.
        let len = if id & 0x40 != 0 { padded.saturating_sub(1) } else { padded };
        let content = &rest[..len];
        data = &rest[padded..];
        Some((id & 0x3F, content))
    })
}

/// Caractéristiques du flux, lues dans les blocs de la première trame audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamInfo {
    /// Fréquence d'échantillonnage ; en DSD, fréquence en bits (2 822 400 pour DSD64).
    pub sample_rate: u32,
    pub channels: u16,
    /// Masque des canaux WAVE (0 : non précisé).
    pub channel_mask: u32,
    pub format: StreamFormat,
    pub total_samples: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamFormat {
    /// Entiers sur `bytes` octets (8 à 32 bits).
    Int { bytes: u8 },
    Float,
    Dsd,
}

/// Analyse les blocs d'une trame (le premier porte `INITIAL_BLOCK`) ; `fallback_rate` sert
/// quand ni les drapeaux ni `ID_SAMPLE_RATE` ne donnent la fréquence (conteneur).
pub(crate) fn stream_info(blocks: &[(BlockHeader, &[u8])], fallback_rate: Option<u32>) -> Option<StreamInfo> {
    let (first, first_data) = blocks.first()?;
    let mut channels = blocks.iter().fold(0u16, |sum, (header, _)| sum.saturating_add(header.channels()));
    let mut channel_mask = 0;
    let mut sample_rate = first.indexed_sample_rate().or(fallback_rate);
    let mut dsd_power = 0;
    for (id, content) in sub_blocks(first_data) {
        match id {
            ID_CHANNEL_INFO => {
                // Plus de 32 canaux que les blocs ne portent pas : sous-bloc abîmé.
                if let Some((count, mask)) = channel_info(content)
                    && count <= channels.max(32)
                {
                    channels = count;
                    channel_mask = mask;
                }
            }
            ID_SAMPLE_RATE if content.len() >= 3 => {
                sample_rate = Some(u32::from(content[0]) | u32::from(content[1]) << 8 | u32::from(content[2]) << 16);
            }
            ID_DSD_BLOCK if !content.is_empty() => dsd_power = content[0],
            _ => {}
        }
    }
    let format = if first.is_dsd() {
        StreamFormat::Dsd
    } else if first.flags & FLOAT_DATA != 0 {
        StreamFormat::Float
    } else {
        StreamFormat::Int { bytes: (first.flags & BYTES_STORED) as u8 + 1 }
    };
    let mut sample_rate = sample_rate.filter(|&rate| rate > 0)?;
    if format == StreamFormat::Dsd {
        // Fréquence en octets, multipliée par 2^dsd_power ; une sortie par bit.
        sample_rate = sample_rate.checked_shl(u32::from(dsd_power))?.checked_mul(8)?;
    }
    (channels > 0).then_some(StreamInfo {
        sample_rate,
        channels,
        channel_mask,
        format,
        total_samples: first.total_samples,
    })
}

/// `ID_CHANNEL_INFO` : nombre de canaux puis masque WAVE de 0 à 4 octets ; au-delà de 255
/// canaux (WavPack 5), nombre sur 12 bits et masque de 3 ou 4 octets.
fn channel_info(content: &[u8]) -> Option<(u16, u32)> {
    let (&count, rest) = content.split_first()?;
    let mask = |bytes: &[u8]| bytes.iter().rev().fold(0u32, |mask, &byte| mask << 8 | u32::from(byte));
    match rest.len() {
        0..=4 => Some((u16::from(count), mask(rest))),
        5 | 6 => {
            let channels = (u16::from(count) | u16::from(rest[1] & 0xF) << 8) + 1;
            Some((channels, mask(&rest[2..])))
        }
        _ => None,
    }
}
