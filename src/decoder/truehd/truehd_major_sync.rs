//! Synchronisation majeure : ce que contient le flux, et quels sous-flux portent chaque
//! présentation.

use super::truehd_bits::BitReader;
use super::truehd_checks as checks;
use super::truehd_decoder::Presentation;
use super::truehd_error::Error;
use super::truehd_layout::{self as layout, Layout};

const TRUEHD_SYNC: u32 = 0xF872_6FBA;
const MLP_SYNC: u32 = 0xF872_6FBB;
const SIGNATURE: u32 = 0xB752;
/// Taille sans extension, CRC compris.
const BASE_SIZE: usize = 28;
const MAX_SUBSTREAMS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    Mlp,
    TrueHd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MajorSync {
    pub codec: Codec,
    pub sample_rate: u32,
    /// Échantillons par canal d'une unité d'accès.
    pub frames: usize,
    pub substreams: usize,
    /// Sous-flux à décoder pour la présentation voulue, un bit chacun.
    pub selected: u32,
    /// Disposition annoncée, dans l'ordre du flux.
    pub layout: Layout,
}

/// `data` commence juste après l'en-tête de l'unité d'accès.
pub(crate) fn is_present(data: &[u8]) -> bool {
    data.first_chunk()
        .is_some_and(|sync| matches!(u32::from_be_bytes(*sync), TRUEHD_SYNC | MLP_SYNC))
}

impl MajorSync {
    /// Rend aussi le nombre d'octets occupés.
    pub fn parse(data: &[u8], wanted: Presentation) -> Result<(Self, usize), Error> {
        let extension = match data.get(25) {
            Some(flags) if data[3] == TRUEHD_SYNC as u8 && flags & 1 != 0 => {
                2 + 2 * usize::from(data.get(26).ok_or(Error::Truncated)? >> 4)
            }
            _ => 0,
        };
        let size = BASE_SIZE + extension;
        let (body, crc) = data
            .get(..size)
            .and_then(|all| all.split_last_chunk::<2>())
            .ok_or(Error::Truncated)?;
        if checks::major_sync(body) != u16::from_be_bytes(*crc) {
            return Err(Error::Checksum("synchronisation majeure"));
        }

        let mut bits = BitReader::new(body);
        let codec = if bits.read(32) == TRUEHD_SYNC {
            Codec::TrueHd
        } else {
            Codec::Mlp
        };
        let format = bits.read(32);
        if bits.read(16) != SIGNATURE {
            return Err(Error::Invalid("signature de synchronisation majeure"));
        }
        let flags = bits.read(16);
        bits.skip(32); // Réservé, débit variable ou non, débit de crête.
        let substreams = bits.read(4) as usize;
        bits.skip(4);
        let substream_info = bits.read(8);
        if substreams == 0 || substreams > MAX_SUBSTREAMS {
            return Err(Error::Unsupported("nombre de sous-flux"));
        }

        let rate_code = match codec {
            Codec::TrueHd => format >> 28,
            Codec::Mlp => format >> 20 & 0xF,
        };
        if rate_code & 7 > 2 {
            return Err(Error::Unsupported("fréquence d'échantillonnage"));
        }
        let base_rate = if rate_code & 8 == 0 { 48_000 } else { 44_100 };

        let (selected, layout) = match codec {
            Codec::TrueHd => truehd_presentation(format, flags, substream_info, substreams, wanted),
            Codec::Mlp => mlp_presentation(format, substreams, wanted)?,
        };
        if selected >> substreams != 0 {
            return Err(Error::Invalid("présentation dans un sous-flux absent"));
        }
        let sync = Self {
            codec,
            sample_rate: base_rate << (rate_code & 7),
            frames: 40 << (rate_code & 7),
            substreams,
            selected,
            layout: layout.ok_or(Error::Unsupported("disposition des canaux"))?,
        };
        Ok((sync, size))
    }
}

/// `substream_info` désigne directement les sous-flux des présentations à 6 (bits 2-3) et
/// à 8 canaux (bits 4-6). Une valeur nulle, interdite, est lue comme « tous ».
fn truehd_presentation(
    format: u32,
    flags: u32,
    substream_info: u32,
    substreams: usize,
    wanted: Presentation,
) -> (u32, Option<Layout>) {
    let or_all = |mask: u32, limit: usize| match mask {
        0 => (1 << substreams.min(limit)) - 1,
        mask => mask,
    };
    let stereo = if format >> 22 & 3 == 3 {
        Layout::MONO
    } else {
        Layout::STEREO
    };
    match wanted {
        Presentation::Stereo => (1, Some(stereo)),
        #[cfg(test)]
        Presentation::Surround => (
            or_all(substream_info >> 2 & 3, 2),
            layout::truehd(format >> 15 & 0x1F, false),
        ),
        Presentation::Full => (
            or_all(substream_info >> 4 & 7, 3),
            layout::truehd(format & 0x1FFF, flags & 0x800 != 0),
        ),
    }
}

fn mlp_presentation(
    format: u32,
    substreams: usize,
    wanted: Presentation,
) -> Result<(u32, Option<Layout>), Error> {
    // 0xF : pas de second groupe de canaux.
    let (first_rate, second_rate) = (format >> 20 & 0xF, format >> 16 & 0xF);
    if second_rate != 0xF && second_rate != first_rate {
        return Err(Error::Unsupported("groupes de fréquences différentes"));
    }
    let layout = layout::mlp(format & 0x1F);
    Ok(match wanted {
        Presentation::Stereo if substreams > 1 => (1, Some(Layout::STEREO)),
        _ => ((1 << substreams) - 1, layout),
    })
}
