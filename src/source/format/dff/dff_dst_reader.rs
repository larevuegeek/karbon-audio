//! Localisation d'un flux DST dans un DSDIFF : PROP SND (FS, CHNL, CMPR = DST), chunk
//! `DST ` (FRTE puis trames) et index `DSTI` facultatif. Les trames ne sont pas lues.

use crate::source::codec::dsd::DstLayout;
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
        bytes[..4].try_into().unwrap_or_default(),
        u64::from_be_bytes(bytes[4..].try_into().unwrap_or_default()),
    ))
}

/// Chunk suivant, contenu impair suivi d'un octet de bourrage.
fn next_chunk(content: u64, size: u64) -> u64 {
    content.saturating_add(size).saturating_add(size & 1)
}

pub(crate) fn read_dff_dst_layout(source: &mut (impl Read + Seek)) -> io::Result<DstLayout> {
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
    let mut compressed = false;
    let mut frames = None;
    let mut index = None;
    let mut position: u64 = 16;
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(12) > end {
            break;
        }
        let (id, size) = chunk_header(source, position)?;
        let content = position + 12;
        match &id {
            b"PROP" if size >= 4 => {
                let mut kind = [0u8; 4];
                source.read_exact(&mut kind)?;
                if &kind == b"SND " {
                    let prop_end = content.saturating_add(size).min(end);
                    let mut child = content + 4;
                    for _ in 0..MAX_CHUNKS {
                        if child.saturating_add(12) > prop_end {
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
                                compressed = &compression == b"DST ";
                            }
                            _ => {}
                        }
                        child = next_chunk(child + 12, child_size);
                    }
                }
            }
            b"DST " => {
                let frames_end = content.saturating_add(size).min(end);
                // FRTE ouvre normalement le chunk ; il est cherché parmi les premiers.
                let mut frame_count = None;
                let mut child = content;
                for _ in 0..4 {
                    if child.saturating_add(12) > frames_end {
                        break;
                    }
                    let (child_id, child_size) = chunk_header(source, child)?;
                    if &child_id == b"FRTE" && child_size >= 6 {
                        let mut bytes = [0u8; 6];
                        source.read_exact(&mut bytes)?;
                        let rate = u16::from_be_bytes([bytes[4], bytes[5]]);
                        if rate != 75 && rate != 0 {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "Cadence de trames DST non standard",
                            ));
                        }
                        frame_count = Some(u64::from(u32::from_be_bytes(bytes[..4].try_into().unwrap_or_default())));
                        break;
                    }
                    if &child_id == b"DSTF" {
                        break;
                    }
                    child = next_chunk(child + 12, child_size);
                }
                frames = Some((content, frames_end, frame_count));
            }
            b"DSTI" => {
                let available = size.min(file_len.saturating_sub(content));
                index = Some((content, available / 12));
            }
            _ => {}
        }
        position = next_chunk(content, size);
    }
    if !compressed {
        return Err(invalid("DSDIFF non compressé en DST"));
    }
    let (frames_start, frames_end, frame_count) = frames.ok_or_else(|| invalid("Chunk DST absent du DSDIFF"))?;
    let sample_rate = sample_rate
        .filter(|&rate| rate > 0)
        .ok_or_else(|| invalid("Fréquence DSDIFF absente"))?;
    let channels = channels
        .filter(|&count| count > 0)
        .ok_or_else(|| invalid("Canaux DSDIFF absents"))?;
    Ok(DstLayout {
        sample_rate,
        channels,
        frame_count,
        frames_start,
        frames_end,
        index,
    })
}

#[cfg(test)]
#[path = "dff_dst_reader_tests.rs"]
mod tests;
