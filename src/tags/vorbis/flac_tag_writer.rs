//! Écriture des tags d'un FLAC natif : `fLaC`, STREAMINFO, puis les blocs conservés dans
//! leur ordre (SEEKTABLE, APPLICATION, CUESHEET, inconnus), le nouveau VORBIS_COMMENT, un
//! bloc PICTURE par image, et PADDING. Le vendeur du commentaire d'origine est gardé.
//!
//! Sur place quand les nouveaux blocs tiennent dans l'espace des anciens : le reste devient
//! PADDING (ou rien, s'il tombe juste). Sinon réécriture avec `padding` octets de
//! remplissage. Un ID3v2 placé devant `fLaC` (hors norme) est retiré : ses champs ont été
//! fondus dans les tags lus.

use super::vorbis_comment::{build_flac_picture, build_vorbis_comment, vorbis_vendor};
use crate::tags::id3::Id3v2Header;
use crate::tags::tag_model::Tags;
use crate::tags::write::file_rewrite::{copy_range, patch_in_place, read_range, rewrite_atomically};
use crate::tags::write::{WriteOptions, WriteOutcome};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

const STREAMINFO: u8 = 0;
const PADDING: u8 = 1;
const VORBIS_COMMENT: u8 = 4;
const PICTURE: u8 = 6;
/// Taille d'un bloc sur 24 bits.
const MAX_BLOCK: usize = (1 << 24) - 1;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

struct FlacLayout {
    /// Position de `fLaC`.
    start: u64,
    /// Blocs d'origine : (type, contenu).
    blocks: Vec<(u8, Vec<u8>)>,
    /// Première trame audio.
    frames: u64,
    len: u64,
}

fn read_layout(file: &mut File) -> io::Result<FlacLayout> {
    let len = file.metadata()?.len();
    let mut start = 0u64;
    while start + 10 <= len {
        let Some(header) = Id3v2Header::parse(&read_range(file, start, 10)?) else { break };
        start += 10 + header.size as u64 + if header.flags & 0x10 != 0 { 10 } else { 0 };
    }
    if start + 4 > len || read_range(file, start, 4)? != b"fLaC" {
        return Err(invalid("Signature fLaC absente"));
    }
    let mut blocks = Vec::new();
    let mut position = start + 4;
    loop {
        if position + 4 > len {
            return Err(invalid("Métadonnées FLAC tronquées"));
        }
        let header = read_range(file, position, 4)?;
        let block_len = u64::from(u32::from_be_bytes([0, header[1], header[2], header[3]]));
        if position + 4 + block_len > len {
            return Err(invalid("Bloc FLAC hors du fichier"));
        }
        let kind = header[0] & 0x7F;
        // Le contenu du remplissage n'est pas lu.
        let content = if kind == PADDING { Vec::new() } else { read_range(file, position + 4, block_len)? };
        blocks.push((kind, content));
        position += 4 + block_len;
        if header[0] & 0x80 != 0 {
            break;
        }
    }
    if blocks.first().is_none_or(|(kind, _)| *kind != STREAMINFO) {
        return Err(invalid("STREAMINFO FLAC absent"));
    }
    Ok(FlacLayout { start, blocks, frames: position, len })
}

/// Blocs de métadonnées encodés, sans remplissage ni drapeau « dernier ».
fn new_blocks(layout: &FlacLayout, tags: &Tags) -> io::Result<Vec<(u8, Vec<u8>)>> {
    let vendor = layout
        .blocks
        .iter()
        .find(|(kind, _)| *kind == VORBIS_COMMENT)
        .and_then(|(_, content)| vorbis_vendor(content))
        .unwrap_or_else(|| concat!("karbon-audio ", env!("CARGO_PKG_VERSION")).to_string());
    let mut blocks: Vec<(u8, Vec<u8>)> =
        layout.blocks.iter().filter(|(kind, _)| !matches!(*kind, PADDING | VORBIS_COMMENT | PICTURE)).cloned().collect();
    blocks.push((VORBIS_COMMENT, build_vorbis_comment(tags, &vendor, false)));
    for picture in &tags.pictures {
        blocks.push((PICTURE, build_flac_picture(picture)));
    }
    if blocks.iter().any(|(_, content)| content.len() > MAX_BLOCK) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Bloc FLAC de plus de 16 Mio (image trop grande)"));
    }
    Ok(blocks)
}

/// Blocs suivis d'un remplissage de `padding` octets (`None` : aucun bloc de remplissage).
fn encode(blocks: &[(u8, Vec<u8>)], padding: Option<usize>) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, (kind, content)) in blocks.iter().enumerate() {
        let last = padding.is_none() && index + 1 == blocks.len();
        out.push(kind | if last { 0x80 } else { 0 });
        out.extend_from_slice(&(content.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(content);
    }
    if let Some(padding) = padding {
        out.push(0x80 | PADDING);
        out.extend_from_slice(&(padding as u32).to_be_bytes()[1..]);
        out.resize(out.len() + padding, 0);
    }
    out
}

pub(crate) fn write_flac_tags(path: &Path, tags: &Tags, options: &WriteOptions) -> io::Result<WriteOutcome> {
    let layout = read_layout(&mut File::open(path)?)?;
    let blocks = new_blocks(&layout, tags)?;
    let core: usize = blocks.iter().map(|(_, content)| 4 + content.len()).sum();
    let available = (layout.frames - layout.start - 4) as usize;
    if layout.start == 0 && !options.force_rewrite {
        let padding = match available.checked_sub(core) {
            Some(0) => Some(None),
            Some(rest) if (4..=4 + MAX_BLOCK).contains(&rest) => Some(Some(rest - 4)),
            _ => None,
        };
        if let Some(padding) = padding {
            patch_in_place(path, &[(4, encode(&blocks, padding))])?;
            return Ok(WriteOutcome::InPlace);
        }
    }
    let metadata = encode(&blocks, Some(options.padding.min(MAX_BLOCK)));
    rewrite_atomically(path, |original, output: &mut dyn Write| {
        output.write_all(b"fLaC")?;
        output.write_all(&metadata)?;
        copy_range(original, layout.frames, layout.len - layout.frames, output)
    })?;
    Ok(WriteOutcome::Rewritten)
}
