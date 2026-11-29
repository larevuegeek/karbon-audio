use crate::analyser::analyse_audio_file;
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
use crate::tags::id3_detector::{has_id3_tag, initial_id3_len, skip_id3_tag};
use std::fs::File;
use std::io::{Read, Result, Seek, SeekFrom};
use std::path::Path;

// Diagnostic temporaire d'un fichier, avec et sans le saut ID3.
pub fn inspect_audio_file(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut header = Vec::with_capacity(16);
    (&mut file).take(16).read_to_end(&mut header)?;

    println!("Fichier : {}", path.display());
    println!("Taille du fichier : {file_len} octets");
    println!("Octets à la position 0 : {header:02X?}");
    println!(
        "Détection de l'en-tête seul : {:?}",
        detect_audio_format(&header)
    );
    println!(
        "Analyse maison (format et codec) : {:?}",
        analyse_audio_file(path)
    );
    #[cfg(feature = "compare-symphonia")]
    crate::analyser::comparison::symphonia_comparison::inspect_with_symphonia(path);

    if !has_id3_tag(&header) {
        println!("Aucun préfixe ID3 au début : pas de saut à tester.");
        if detect_audio_format(&header) == AudioFormatResult::Detected(AudioFileFormat::Flac) {
            return super::flac::inspect_flac_metadata(&mut file, 0);
        }
        inspect_mpeg_near_offset(&mut file, 0)?;
        return Ok(());
    }
    let audio_offset = initial_id3_len(&header)?;

    println!("Préfixe ID3, version 2.{}.{}", header[3], header[4]);
    println!("Octets de taille ID3 : {:02X?}", &header[6..10]);
    let footer_size = if header[3] == 4 && header[5] & 0x10 != 0 {
        10
    } else {
        0
    };
    let tag_size = audio_offset - 10 - footer_size;
    println!("Taille ID3 annoncée, hors en-tête/footer : {tag_size} octets");
    println!("Position annoncée après le tag : {audio_offset}");
    let first_tag_end = audio_offset;
    skip_id3_tag(&mut file, &mut header)?;
    let audio_offset = file.stream_position()? - header.len() as u64;
    if audio_offset != first_tag_end {
        println!("Après les tags successifs, position examinée : {audio_offset}");
    }
    println!("Octets à la position {audio_offset} : {header:02X?}");
    println!(
        "Détection après le saut : {:?}",
        detect_audio_format(&header)
    );
    if detect_audio_format(&header) == AudioFormatResult::Detected(AudioFileFormat::Flac) {
        return super::flac::inspect_flac_metadata(&mut file, audio_offset);
    }
    println!(
        "Ce résultat teste seulement la position annoncée après un tag, sans confirmer les trames suivantes."
    );
    if detect_audio_format(&header) == AudioFormatResult::Unknown {
        inspect_mpeg_near_offset(&mut file, audio_offset)?;
    }
    Ok(())
}

// Diagnostic uniquement : recherche bornée, aucun changement au lecteur de production.
fn inspect_mpeg_near_offset(file: &mut File, expected_offset: u64) -> Result<()> {
    const WINDOW_LEN: u64 = 64 * 1024;
    // Examiner aussi les 16 octets précédents pour repérer un léger dépassement.
    let start = expected_offset.saturating_sub(16);
    file.seek(SeekFrom::Start(start))?;
    let mut window = Vec::with_capacity(WINDOW_LEN as usize);
    file.take(WINDOW_LEN).read_to_end(&mut window)?;
    println!(
        "Recherche diagnostic : {} octets lus à partir de {start} (limite 64 Kio).",
        window.len()
    );
    let preview_len = window.len().min(80);
    println!(
        "Octets autour de la position attendue : {:02X?}",
        &window[..preview_len]
    );

    let expected_index = (expected_offset - start) as usize;
    if let Some(relative) = window[expected_index.min(window.len())..]
        .iter()
        .position(|&byte| byte != 0)
    {
        println!(
            "Premier octet non nul après la position attendue : {} (écart +{relative} octets).",
            expected_offset + relative as u64
        );
    } else {
        println!("Aucun octet non nul après la position attendue dans cette fenêtre.");
    }

    if let Some(index) = window[expected_index.min(window.len())..]
        .windows(3)
        .position(has_id3_tag)
    {
        println!(
            "Préfixe ID3 observé après la position attendue : {} (tag non validé).",
            expected_offset + index as u64
        );
    }

    let candidate = window.windows(4).position(|bytes| {
        detect_audio_format(bytes) == AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    });
    if let Some(index) = candidate {
        let position = start + index as u64;
        let difference = i128::from(position) - i128::from(expected_offset);
        let end = (index + 16).min(window.len());
        println!(
            "Premier en-tête MPEG plausible dans la fenêtre : position {position}, écart {difference:+} octets."
        );
        println!("Octets à cette position : {:02X?}", &window[index..end]);
        println!(
            "Indice à examiner : une signature isolée peut être un faux positif ; les trames suivantes ne sont pas confirmées."
        );
    } else {
        println!(
            "Aucun en-tête MPEG accepté par nos règles dans cette fenêtre ; le reste du fichier n'a pas été parcouru."
        );
    }
    super::mpeg_audio::inspect_frame_sequences(&window, start, expected_offset);
    Ok(())
}
