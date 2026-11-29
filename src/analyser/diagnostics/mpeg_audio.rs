//! Affichage temporaire de la recherche MPEG dans les octets déjà lus.

use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
use crate::source::codec::mpeg_audio::{
    find_mpeg_frame_sequence, frame_hint, three_headers,
};

pub(super) fn inspect_frame_sequences(window: &[u8], start: u64, expected_offset: u64) {
    if let Some((index, bytes)) = window.windows(4).enumerate().find(|(_, bytes)| {
        detect_audio_format(bytes) == AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    }) {
        if let Some(hint) = frame_hint(bytes) {
            let position = start + index as u64;
            let next = index + hint.length;
            println!(
                "Premier candidat : Layer {}, {} bit/s, {} Hz, longueur annoncée {} octets.",
                hint.layer, hint.bitrate, hint.sample_rate, hint.length
            );
            if let Some(header) = window.get(next..next + 4) {
                println!(
                    "En-tête suivant attendu à {} : {header:02X?} ; résultat de nos règles : {:?}.",
                    position + hint.length as u64,
                    detect_audio_format(header)
                );
            } else {
                println!(
                    "En-tête suivant hors de la fenêtre : ce candidat ne peut pas être vérifié ici."
                );
            }
            println!(
                "Le premier candidat possède trois en-têtes cohérents : {}.",
                three_headers(window, index).is_some()
            );
        } else {
            println!("Longueur du premier candidat non calculable ici (free format).");
        }
    }

    let sequence = find_mpeg_frame_sequence(window);
    if let Some(positions) = sequence {
        let first_position = start + positions[0] as u64;
        let difference = i128::from(first_position) - i128::from(expected_offset);
        println!(
            "Première suite de trois en-têtes MPEG cohérents : position {first_position}, écart {difference:+} octets."
        );
        for index in positions {
            let hint = frame_hint(&window[index..index + 4]).unwrap();
            println!(
                "  Position {} : {:02X?}, Layer {}, {} bit/s, {} Hz, longueur {} octets.",
                start + index as u64,
                &window[index..index + 4],
                hint.layer,
                hint.bitrate,
                hint.sample_rate,
                hint.length
            );
        }
        println!(
            "Cohérence des en-têtes seulement : contenu audio et CRC non validés. Ce n'est pas nécessairement la première trame du fichier."
        );
    } else {
        println!(
            "Aucune suite de trois en-têtes MPEG cohérents dans cette fenêtre selon nos règles ; cela ne prouve pas l'absence d'audio ailleurs."
        );
    }
}
