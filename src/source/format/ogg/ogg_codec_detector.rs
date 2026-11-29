//! Identification du premier codec audio reconnu dans les pages BOS Ogg.
//! Budget : 64 Kio supplémentaires lus, 256 pages, 512 octets de préfixe de paquet.
//! Aucun assemblage général de paquets, CRC ou décodage des échantillons.

use crate::source::codec::AudioCodec;
use std::io::{self, Read, Seek, SeekFrom};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_limited(
    source: &mut impl Read,
    remaining: &mut usize,
    bytes: &mut [u8],
) -> io::Result<bool> {
    if bytes.len() > *remaining {
        return Ok(false);
    }
    *remaining -= bytes.len();
    source.read_exact(bytes)?;
    Ok(true)
}

fn packet_codec(packet: &[u8], complete_length: usize) -> io::Result<AudioCodec> {
    use crate::source::codec::{flac, opus, speex, vorbis};
    if packet.starts_with(b"\x01vorbis") {
        return vorbis::identify_ogg_vorbis(packet);
    }
    if packet.starts_with(b"OpusHead") {
        return opus::identify_ogg_opus(packet, complete_length);
    }
    if packet.starts_with(b"\x7FFLAC") {
        return flac::identify_ogg_flac(packet);
    }
    if packet.starts_with(b"Speex   ") {
        return speex::identify_ogg_speex(packet);
    }
    Ok(AudioCodec::Unknown)
}

pub(crate) fn read_ogg_codec(
    source: &mut (impl Read + Seek),
    start: u64,
) -> io::Result<AudioCodec> {
    let end = source.seek(SeekFrom::End(0))?;
    let mut position = start;
    let mut remaining = 64 * 1024;
    for _ in 0..256 {
        if position == end {
            return Ok(AudioCodec::Unknown);
        }
        if position > end || end - position < 27 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "En-tête de page Ogg tronqué",
            ));
        }
        source.seek(SeekFrom::Start(position))?;
        let mut page = [0; 27];
        if !read_limited(source, &mut remaining, &mut page)? {
            return Ok(AudioCodec::Unknown);
        }
        if &page[..4] != b"OggS" || page[4] != 0 || page[5] & 0xF8 != 0 {
            return Err(invalid("En-tête de page Ogg incohérent"));
        }
        // Toutes les pages BOS initiales précèdent les pages de données.
        if page[5] & 2 == 0 {
            return Ok(AudioCodec::Unknown);
        }
        if page[5] & 1 != 0 || page[18..22] != [0; 4] {
            return Err(invalid("Page BOS Ogg incohérente"));
        }
        let segments = usize::from(page[26]);
        let mut lacing = [0; 255];
        if !read_limited(source, &mut remaining, &mut lacing[..segments])? {
            return Ok(AudioCodec::Unknown);
        }
        let content = position + 27 + segments as u64;
        let body_len: u64 = lacing[..segments].iter().map(|&size| u64::from(size)).sum();
        let next = content
            .checked_add(body_len)
            .ok_or_else(|| invalid("Taille de page Ogg trop grande"))?;
        if next > end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Contenu de page Ogg tronqué",
            ));
        }
        if let Some(last) = lacing[..segments].iter().position(|&size| size < 255) {
            let packet_len: usize = lacing[..=last].iter().map(|&size| usize::from(size)).sum();
            let mut packet = [0; 512];
            let count = packet_len.min(packet.len());
            if !read_limited(source, &mut remaining, &mut packet[..count])? {
                return Ok(AudioCodec::Unknown);
            }
            let codec = packet_codec(&packet[..count], packet_len)?;
            if codec != AudioCodec::Unknown {
                return Ok(codec);
            }
        }
        // Un premier paquet réparti sur plusieurs pages reste non identifié.
        position = next;
    }
    Ok(AudioCodec::Unknown)
}

#[cfg(test)]
#[path = "ogg_codec_detector_tests.rs"]
mod tests;
