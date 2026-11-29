//! Image disque SACD (.iso) : secteurs de 2 048 octets, TOC maître au secteur 510 (`SACDMTOC`,
//! copie au secteur 520), puis une zone stéréo (`TWOCHTOC`) et une zone multicanal
//! (`MULCHTOC`), chacune décrite par deux copies de son TOC. Le TOC d'une zone donne la
//! fréquence (64·44,1 kHz), le codage (DST ou DSD brut), les canaux, la durée, les secteurs
//! audio et, dans ses sous-blocs `SACDTRL1` et `SACDTRL2`, les pistes (secteurs et instants).
//! Les entiers sont gros-boutistes ; les instants sont des minutes, secondes et trames de
//! 1/75 s.

use crate::decoder::{invalid_data, unsupported};
use std::io::{self, Read, Seek, SeekFrom};

pub(crate) const SECTOR_BYTES: u64 = 2048;
pub(crate) const MASTER_TOC_SECTOR: u64 = 510;
/// Copie du TOC maître.
const MASTER_TOC_COPY: u64 = 520;
/// Trames audio par seconde.
pub(crate) const FRAMES_PER_SECOND: u64 = 75;
const MAX_TRACKS: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SacdTrack {
    /// Première trame de la piste dans la zone, et durée en trames.
    pub start_frame: u64,
    pub frames: u64,
    pub first_sector: u64,
    pub sectors: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SacdArea {
    pub channels: u16,
    /// Fréquence en bits par seconde (2 822 400 pour DSD64).
    pub sample_rate: u32,
    /// Trames compressées en DST (sinon DSD brut entrelacé octet par octet).
    pub dst: bool,
    pub first_sector: u64,
    /// Dernier secteur audio, inclus.
    pub last_sector: u64,
    /// Durée de la zone en trames.
    pub frames: u64,
    pub tracks: Vec<SacdTrack>,
}

impl SacdArea {
    /// Octets DSD par canal et par trame (4 704 en DSD64).
    pub(crate) fn frame_bytes(&self) -> usize {
        (u64::from(self.sample_rate) / FRAMES_PER_SECOND / 8) as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SacdDisc {
    pub stereo: Option<SacdArea>,
    pub multichannel: Option<SacdArea>,
}

impl SacdDisc {
    /// Zone lue par défaut : la stéréo, à défaut la multicanal.
    pub(crate) fn default_area(&self) -> Option<&SacdArea> {
        self.stereo.as_ref().or(self.multichannel.as_ref())
    }
}

fn read_sector(source: &mut (impl Read + Seek), sector: u64, bytes: &mut [u8; SECTOR_BYTES as usize]) -> io::Result<bool> {
    let file_len = source.seek(SeekFrom::End(0))?;
    if (sector + 1) * SECTOR_BYTES > file_len {
        return Ok(false);
    }
    source.seek(SeekFrom::Start(sector * SECTOR_BYTES))?;
    source.read_exact(bytes)?;
    Ok(true)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// Instant (minutes, secondes, trames) en trames.
pub(crate) fn time_to_frames(minutes: u8, seconds: u8, frames: u8) -> u64 {
    (u64::from(minutes) * 60 + u64::from(seconds)) * FRAMES_PER_SECOND + u64::from(frames)
}

/// TOC maître au secteur 510 (ou sa copie au secteur 520) : signature de l'image disque.
pub(crate) fn has_master_toc(source: &mut (impl Read + Seek)) -> io::Result<bool> {
    let mut sector = [0u8; SECTOR_BYTES as usize];
    for index in [MASTER_TOC_SECTOR, MASTER_TOC_COPY] {
        if read_sector(source, index, &mut sector)? && sector.starts_with(b"SACDMTOC") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sonde commune aux lecteurs : une image SACD ne porte aucune signature en tête, mais
/// commence par des secteurs réservés nuls ; seul ce cas coûte une lecture au secteur 510.
/// Renvoie le codec de la zone lue par défaut ; la position de la source est rétablie.
pub(crate) fn probe_sacd_image(source: &mut (impl Read + Seek), header: &[u8]) -> io::Result<Option<crate::source::codec::AudioCodec>> {
    use crate::source::codec::AudioCodec;
    let after = source.stream_position()?;
    if header.len() < 16 || header.iter().any(|&byte| byte != 0) || after != header.len() as u64 {
        return Ok(None);
    }
    let codec = if has_master_toc(source)? {
        Some(match read_sacd_disc(source).ok().as_ref().and_then(SacdDisc::default_area) {
            Some(area) if area.dst => AudioCodec::Dst,
            Some(_) => AudioCodec::Dsd,
            None => AudioCodec::Unknown,
        })
    } else {
        None
    };
    source.seek(SeekFrom::Start(after))?;
    Ok(codec)
}

pub(crate) fn read_sacd_disc(source: &mut (impl Read + Seek)) -> io::Result<SacdDisc> {
    let mut master = [0u8; SECTOR_BYTES as usize];
    let found = read_sector(source, MASTER_TOC_SECTOR, &mut master)? && master.starts_with(b"SACDMTOC")
        || read_sector(source, MASTER_TOC_COPY, &mut master)? && master.starts_with(b"SACDMTOC");
    if !found {
        return Err(invalid_data("TOC maître SACD absent"));
    }
    let area = |source: &mut _, first: u32, second: u32, length: u16, id: &[u8; 8]| -> io::Result<Option<SacdArea>> {
        if first == 0 || length == 0 {
            return Ok(None);
        }
        // Copie de secours si la première est illisible.
        match read_area(source, u64::from(first), length, id) {
            Ok(area) => Ok(Some(area)),
            Err(error) if second != 0 => read_area(source, u64::from(second), length, id).map(Some).or(Err(error)),
            Err(error) => Err(error),
        }
    };
    let stereo = area(source, u32_at(&master, 0x40), u32_at(&master, 0x44), u16_at(&master, 0x54), b"TWOCHTOC")?;
    let multichannel = area(source, u32_at(&master, 0x48), u32_at(&master, 0x4C), u16_at(&master, 0x56), b"MULCHTOC")?;
    if stereo.is_none() && multichannel.is_none() {
        return Err(invalid_data("SACD sans zone audio"));
    }
    Ok(SacdDisc { stereo, multichannel })
}

/// TOC d'une zone (`length` secteurs à partir de `first`) et ses listes de pistes.
fn read_area(source: &mut (impl Read + Seek), first: u64, length: u16, id: &[u8; 8]) -> io::Result<SacdArea> {
    let mut toc = [0u8; SECTOR_BYTES as usize];
    if !read_sector(source, first, &mut toc)? || !toc.starts_with(id) {
        return Err(invalid_data("TOC de zone SACD invalide"));
    }
    let rate_code = toc[0x14];
    if rate_code != 4 {
        return Err(unsupported("Fréquence SACD non prise en charge"));
    }
    let dst = match toc[0x15] & 0x0F {
        0 => true,
        2 | 3 => false,
        _ => return Err(unsupported("Codage SACD inconnu")),
    };
    let channels = u16::from(toc[0x20]);
    if !(1..=6).contains(&channels) {
        return Err(unsupported("Nombre de canaux SACD non pris en charge"));
    }
    let first_sector = u64::from(u32_at(&toc, 0x48));
    let last_sector = u64::from(u32_at(&toc, 0x4C));
    if last_sector < first_sector {
        return Err(invalid_data("Secteurs audio SACD incohérents"));
    }
    let frames = time_to_frames(toc[0x40], toc[0x41], toc[0x42]);
    let count = usize::from(toc[0x45]).min(MAX_TRACKS);

    // Sous-blocs du TOC : secteurs (`SACDTRL1`) et instants (`SACDTRL2`) des pistes.
    let mut sectors = None;
    let mut times = None;
    let mut sector = [0u8; SECTOR_BYTES as usize];
    for index in 1..u64::from(length) {
        if !read_sector(source, first + index, &mut sector)? {
            break;
        }
        if sector.starts_with(b"SACDTRL1") {
            sectors = Some(sector);
        } else if sector.starts_with(b"SACDTRL2") {
            times = Some(sector);
        }
    }
    let mut tracks = Vec::with_capacity(count);
    if let (Some(sectors), Some(times)) = (sectors, times) {
        let length_offset = 8 + 4 * MAX_TRACKS;
        for track in 0..count {
            let entry = 8 + 4 * track;
            let length = length_offset + 4 * track;
            tracks.push(SacdTrack {
                start_frame: time_to_frames(times[entry], times[entry + 1], times[entry + 2]),
                frames: time_to_frames(times[length], times[length + 1], times[length + 2]),
                first_sector: u64::from(u32_at(&sectors, entry)),
                sectors: u64::from(u32_at(&sectors, length)),
            });
        }
    }
    Ok(SacdArea {
        channels,
        sample_rate: 64 * 44_100,
        dst,
        first_sector,
        last_sector,
        frames,
        tracks,
    })
}
