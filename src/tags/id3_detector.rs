use std::io::{self, Read, Result, Seek, SeekFrom};

/// Reconnaît uniquement le préfixe ID3v2, sans valider le tag ni lire le fichier.
pub(crate) fn has_id3_tag(header: &[u8]) -> bool {
    header.starts_with(b"ID3")
}

/// Saute jusqu'à 16 tags ID3 initiaux consécutifs, sans charger leurs contenus.
/// À appeler après la lecture initiale, avec le curseur juste après les octets de `header`.
/// Sans préfixe ID3, le curseur et le tampon restent inchangés.
pub(crate) fn skip_id3_tag(source: &mut (impl Read + Seek), header: &mut Vec<u8>) -> Result<()> {
    for _ in 0..16 {
        if !has_id3_tag(header) {
            return Ok(());
        }

        let tag_len = initial_id3_len(header)?;
        // Retrouver le début de l'en-tête, même si la source ne commençait pas à 0.
        let tag_start = source.stream_position()? - header.len() as u64;
        let audio_offset = tag_start.checked_add(tag_len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Position après ID3 trop grande")
        })?;
        // Un seek peut réussir au-delà de la fin : vérifier la limite avant le saut.
        let file_len = source.seek(SeekFrom::End(0))?;
        if audio_offset > file_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Le tag ID3 annoncé dépasse la fin du fichier",
            ));
        }

        // Sauter les métadonnées sans les charger, puis examiner le vrai en-tête.
        source.seek(SeekFrom::Start(audio_offset))?;
        header.clear();
        (&mut *source).take(16).read_to_end(header)?;
    }
    if has_id3_tag(header) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Trop de tags ID3 initiaux consécutifs",
        ));
    }
    Ok(())
}

/// Vérifie l'en-tête ID3v2.2/2.3/2.4 et calcule la longueur totale à sauter.
/// Cette longueur inclut l'en-tête et l'éventuel footer, dont le contenu n'est pas validé.
pub(crate) fn initial_id3_len(header: &[u8]) -> Result<u64> {
    if !has_id3_tag(header) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Préfixe ID3 absent",
        ));
    }
    if header.len() < 10 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "En-tête ID3 incomplet",
        ));
    }
    if !matches!(header[3], 2..=4) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Version ID3 non prise en charge (2.2/2.3/2.4 uniquement)",
        ));
    }
    let reserved_flags = match header[3] {
        2 => 0x3F,
        3 => 0x1F,
        _ => 0x0F,
    };
    if header[4] == 0xFF
        || header[5] & reserved_flags != 0
        || header[6..10].iter().any(|byte| byte & 0x80 != 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "En-tête ID3 incohérent",
        ));
    }

    // Chaque octet de taille apporte sept bits, et non huit (taille synchsafe).
    let tag_size = header[6..10]
        .iter()
        .fold(0_u64, |size, &byte| (size << 7) | u64::from(byte));
    let footer_size = if header[3] == 4 && header[5] & 0x10 != 0 {
        10
    } else {
        0
    };
    Ok(10 + tag_size + footer_size)
}
