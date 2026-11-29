//! Description DSF : tailles incluant les en-têtes, entiers little-endian.
//! Seuls les 80 premiers octets sont nécessaires ; aucun échantillon n'est lu.

use std::io::{self, Read, Seek, SeekFrom};

use crate::source::codec::AudioCodec;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_dsf_codec(
    source: &mut (impl Read + Seek),
    start: u64,
    header: &[u8],
) -> io::Result<AudioCodec> {
    // La signature peut être reconnue dès 12 octets, même dans un fichier tronqué.
    if header.len() < 16 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Description DSF tronquée",
        ));
    }
    // L'appelant a déjà reconnu DSD + taille 28 et fourni au plus 16 octets.
    let mut description = [0; 80];
    description[..16].copy_from_slice(header);
    let physical_end = source.seek(SeekFrom::End(0))?;
    let description_end = start
        .checked_add(80)
        .ok_or_else(|| invalid("Position DSF trop grande"))?;
    if description_end > physical_end {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Description DSF tronquée",
        ));
    }
    source.seek(SeekFrom::Start(start + 16))?;
    source.read_exact(&mut description[16..])?;

    let size = u64::from_le_bytes(description[12..20].try_into().unwrap());
    if size < 80 {
        return Err(invalid("Taille DSF trop petite pour sa description"));
    }
    let end = start
        .checked_add(size)
        .ok_or_else(|| invalid("Taille DSF trop grande"))?;
    if end > physical_end {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "DSF dépasse la fin du fichier",
        ));
    }
    if &description[28..32] != b"fmt " {
        return Err(invalid("Chunk fmt DSF absent à la position attendue"));
    }
    let format_size = u64::from_le_bytes(description[32..40].try_into().unwrap());
    if format_size < 52 || format_size > size - 28 {
        return Err(invalid("Taille du chunk fmt DSF incohérente"));
    }
    let word =
        |offset: usize| u32::from_le_bytes(description[offset..offset + 4].try_into().unwrap());
    if word(40) != 1 || word(44) != 0 {
        // Version ou identifiant futur : conserver DSF, sans inventer son codec.
        return Ok(AudioCodec::Unknown);
    }
    let expected_channels = match word(48) {
        1 => 1,
        2 => 2,
        3 => 3,
        4 | 5 => 4,
        6 => 5,
        7 => 6,
        _ => return Err(invalid("Disposition des canaux DSF inconnue")),
    };
    if word(52) != expected_channels
        || word(56) == 0
        || !matches!(word(60), 1 | 8)
        || word(72) != 4096
        || word(76) != 0
    {
        return Err(invalid("Paramètres de la description DSF incohérents"));
    }
    // 1 et 8 décrivent l'ordre des bits DSD, pas une profondeur PCM.
    Ok(AudioCodec::Dsd)
}

#[cfg(test)]
#[path = "dsf_codec_detector_tests.rs"]
mod tests;
