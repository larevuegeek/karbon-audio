//! Localisation des données d'un DSDIFF (Philips) : FRM8 / PROP SND (FS, CHNL, CMPR) / DSD.
//! Big-endian, tailles sur 8 octets hors en-tête, contenus impairs suivis d'un octet de bourrage.

use crate::source::codec::dsd::{DsdInterleave, DsdLayout};
use std::io::{self, Read, Seek, SeekFrom};

const MAX_CHUNKS: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn chunk_header(source: &mut (impl Read + Seek), position: u64) -> io::Result<([u8; 4], u64)> {
    source.seek(SeekFrom::Start(position))?;
    let mut bytes = [0u8; 12];
    source.read_exact(&mut bytes)?;
    Ok((
        bytes[..4].try_into().unwrap(),
        u64::from_be_bytes(bytes[4..].try_into().unwrap()),
    ))
}

pub(crate) fn read_dff_layout(source: &mut (impl Read + Seek)) -> io::Result<DsdLayout> {
    let file_len = source.seek(SeekFrom::End(0))?;
    let (id, size) = chunk_header(source, 0)?;
    let mut kind = [0u8; 4];
    source.read_exact(&mut kind)?;
    if &id != b"FRM8" || &kind != b"DSD " {
        return Err(invalid("En-tête DSDIFF absent"));
    }
    let end = 12u64.saturating_add(size).min(file_len);

    let mut sample_rate = None;
    let mut channels = None;
    let mut position = 16;
    for _ in 0..MAX_CHUNKS {
        if position + 12 > end {
            break;
        }
        let (id, size) = chunk_header(source, position)?;
        let content = position + 12;
        match &id {
            b"PROP" => {
                let mut kind = [0u8; 4];
                source.read_exact(&mut kind)?;
                if &kind == b"SND " {
                    let prop_end = content.saturating_add(size).min(end);
                    let mut child = content + 4;
                    for _ in 0..MAX_CHUNKS {
                        if child + 12 > prop_end {
                            break;
                        }
                        let (child_id, child_size) = chunk_header(source, child)?;
                        match &child_id {
                            b"FS  " if child_size >= 4 => {
                                let mut rate = [0u8; 4];
                                source.read_exact(&mut rate)?;
                                sample_rate = Some(u32::from_be_bytes(rate));
                            }
                            b"CHNL" if child_size >= 2 => {
                                let mut count = [0u8; 2];
                                source.read_exact(&mut count)?;
                                channels = Some(u16::from_be_bytes(count));
                            }
                            b"CMPR" if child_size >= 4 => {
                                let mut compression = [0u8; 4];
                                source.read_exact(&mut compression)?;
                                if &compression != b"DSD " {
                                    return Err(io::Error::new(
                                        io::ErrorKind::Unsupported,
                                        "DSDIFF compressé (DST) non pris en charge",
                                    ));
                                }
                            }
                            _ => {}
                        }
                        child = (child + 12)
                            .saturating_add(child_size)
                            .saturating_add(child_size & 1);
                    }
                }
            }
            b"DSD " => {
                let sample_rate = sample_rate.filter(|&rate| rate > 0).ok_or_else(|| invalid("Fréquence DSDIFF absente"))?;
                let channels = channels.filter(|&count| count > 0).ok_or_else(|| invalid("Canaux DSDIFF absents"))?;
                let available = size.min(file_len.saturating_sub(content));
                let data_len = available - available % u64::from(channels);
                return Ok(DsdLayout {
                    sample_rate,
                    channels,
                    interleave: DsdInterleave::Bytes,
                    data_offset: content,
                    data_len,
                    total_bits: data_len / u64::from(channels) * 8,
                });
            }
            b"DST " => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "DSDIFF compressé (DST) non pris en charge",
                ));
            }
            _ => {}
        }
        position = content.saturating_add(size).saturating_add(size & 1);
    }
    Err(invalid("Chunk DSD absent du DSDIFF"))
}
