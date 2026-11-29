//! En-têtes Vorbis : identification (section 4.2.2) et configuration (section 4.2.4) :
//! livres, planchers, résidus, correspondances (mappings) et modes.

use super::vorbis_bit_reader::VorbisBitReader;
use super::vorbis_codebook::{VorbisCodebook, ilog};
use super::vorbis_floor::VorbisFloor;
use super::vorbis_residue::VorbisResidue;
use crate::decoder::{invalid_data, unsupported};
use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VorbisIdentification {
    pub channels: u8,
    pub sample_rate: u32,
    /// Exposants des tailles de bloc courte et longue (6 à 13).
    pub short_exponent: u8,
    pub long_exponent: u8,
}

pub(crate) struct VorbisMapping {
    /// Couples (magnitude, angle).
    pub couplings: Vec<(u8, u8)>,
    /// Sous-ensemble de chaque canal.
    pub multiplex: Vec<u8>,
    /// Plancher et résidu de chaque sous-ensemble.
    pub submaps: Vec<(u8, u8)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct VorbisMode {
    pub long: bool,
    pub mapping: u8,
}

pub(crate) struct VorbisSetup {
    pub codebooks: Vec<VorbisCodebook>,
    pub floors: Vec<VorbisFloor>,
    pub residues: Vec<VorbisResidue>,
    pub mappings: Vec<VorbisMapping>,
    pub modes: Vec<VorbisMode>,
}

fn check_header(packet: &[u8], kind: u8) -> io::Result<&[u8]> {
    match packet {
        [first, b'v', b'o', b'r', b'b', b'i', b's', rest @ ..] if *first == kind => Ok(rest),
        _ => Err(invalid_data("En-tête Vorbis invalide")),
    }
}

pub(crate) fn read_vorbis_identification(packet: &[u8]) -> io::Result<VorbisIdentification> {
    let body = check_header(packet, 1)?;
    if body.len() < 23 {
        return Err(invalid_data("En-tête d'identification Vorbis tronqué"));
    }
    if body[..4] != [0; 4] {
        return Err(unsupported("Version de Vorbis non prise en charge"));
    }
    let channels = body[4];
    let sample_rate = u32::from_le_bytes(body[5..9].try_into().unwrap());
    let short_exponent = body[21] & 0x0F;
    let long_exponent = body[21] >> 4;
    if channels == 0 || sample_rate == 0 {
        return Err(invalid_data("Description Vorbis incohérente"));
    }
    if !(6..=13).contains(&short_exponent)
        || !(short_exponent..=13).contains(&long_exponent)
        || body[22] & 1 == 0
    {
        return Err(invalid_data("Tailles de bloc Vorbis invalides"));
    }
    Ok(VorbisIdentification {
        channels,
        sample_rate,
        short_exponent,
        long_exponent,
    })
}

pub(crate) fn read_vorbis_setup(
    packet: &[u8],
    identification: &VorbisIdentification,
) -> io::Result<VorbisSetup> {
    let mut reader = VorbisBitReader::new(check_header(packet, 5)?);
    let reader = &mut reader;

    let count = reader.read(8)? + 1;
    let mut codebooks = Vec::with_capacity(count as usize);
    for _ in 0..count {
        codebooks.push(VorbisCodebook::read(reader)?);
    }

    // Transformations temporelles : réservées, toutes nulles.
    for _ in 0..reader.read(6)? + 1 {
        if reader.read(16)? != 0 {
            return Err(invalid_data("Transformation temporelle Vorbis invalide"));
        }
    }

    let count = reader.read(6)? + 1;
    let mut floors = Vec::with_capacity(count as usize);
    for _ in 0..count {
        floors.push(VorbisFloor::read(
            reader,
            &codebooks,
            identification.short_exponent,
            identification.long_exponent,
        )?);
    }

    let count = reader.read(6)? + 1;
    let mut residues = Vec::with_capacity(count as usize);
    for _ in 0..count {
        residues.push(VorbisResidue::read(reader, &codebooks)?);
    }

    let count = reader.read(6)? + 1;
    let mut mappings = Vec::with_capacity(count as usize);
    for _ in 0..count {
        mappings.push(read_mapping(
            reader,
            identification.channels,
            floors.len(),
            residues.len(),
        )?);
    }

    let count = reader.read(6)? + 1;
    let mut modes = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let long = reader.read_bool()?;
        let window = reader.read(16)?;
        let transform = reader.read(16)?;
        let mapping = reader.read(8)?;
        if window != 0 || transform != 0 || mapping as usize >= mappings.len() {
            return Err(invalid_data("Mode Vorbis invalide"));
        }
        modes.push(VorbisMode {
            long,
            mapping: mapping as u8,
        });
    }
    if !reader.read_bool()? {
        return Err(invalid_data("Bit de fin de configuration Vorbis absent"));
    }
    Ok(VorbisSetup {
        codebooks,
        floors,
        residues,
        mappings,
        modes,
    })
}

fn read_mapping(
    reader: &mut VorbisBitReader<'_>,
    channels: u8,
    floors: usize,
    residues: usize,
) -> io::Result<VorbisMapping> {
    if reader.read(16)? != 0 {
        return Err(invalid_data("Type de correspondance Vorbis invalide"));
    }
    let submap_count = if reader.read_bool()? {
        reader.read(4)? + 1
    } else {
        1
    };
    let mut couplings = Vec::new();
    if reader.read_bool()? {
        let steps = reader.read(8)? + 1;
        let bits = ilog(u32::from(channels) - 1);
        for _ in 0..steps {
            let magnitude = reader.read(bits)?;
            let angle = reader.read(bits)?;
            if magnitude == angle || magnitude >= u32::from(channels) || angle >= u32::from(channels) {
                return Err(invalid_data("Couplage de canaux Vorbis invalide"));
            }
            couplings.push((magnitude as u8, angle as u8));
        }
    }
    if reader.read(2)? != 0 {
        return Err(invalid_data("Bits réservés de correspondance Vorbis non nuls"));
    }
    let mut multiplex = vec![0u8; usize::from(channels)];
    if submap_count > 1 {
        for value in &mut multiplex {
            let submap = reader.read(4)?;
            if submap >= submap_count {
                return Err(invalid_data("Multiplexage de canaux Vorbis invalide"));
            }
            *value = submap as u8;
        }
    }
    let mut submaps = Vec::with_capacity(submap_count as usize);
    for _ in 0..submap_count {
        reader.read(8)?;
        let floor = reader.read(8)? as usize;
        let residue = reader.read(8)? as usize;
        if floor >= floors || residue >= residues {
            return Err(invalid_data("Sous-ensemble de correspondance Vorbis invalide"));
        }
        submaps.push((floor as u8, residue as u8));
    }
    Ok(VorbisMapping {
        couplings,
        multiplex,
        submaps,
    })
}

/// Paquet d'identification Vorbis valide.
pub(crate) fn is_vorbis_identification(packet: &[u8]) -> bool {
    read_vorbis_identification(packet).is_ok()
}

#[cfg(test)]
#[path = "vorbis_setup_tests.rs"]
mod tests;
