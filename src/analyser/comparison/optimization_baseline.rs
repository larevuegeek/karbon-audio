//! Référence temporaire v1, figée le 20 octobre 2026 avant optimisation MPEG/AC-3.
//! Le lecteur, la recherche MPEG et la confirmation AC-3 sont conservés ici.
//! Les autres détecteurs et les tags sont partagés : ils ne changent pas dans cette étape.
use std::io::{self, Read, Result, Seek};
use crate::tags::id3_detector::skip_id3_tag;
use crate::analyser::AudioAnalysis;
use crate::source::codec::{AudioCodec, detect_audio_codec};
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
// Copie figée : certains éléments de la v1 ne servent plus, on ne la retouche pas.
#[allow(dead_code)]
mod mpeg_audio_detector;
#[allow(dead_code)]
mod ac3_detector;

#[cfg(test)]
pub(super) fn mpeg_hint(bytes: &[u8]) -> Option<(u8, u8, u32, u32, usize)> {
    mpeg_audio_detector::frame_hint(bytes).map(|hint|
        (hint.version_bits, hint.layer, hint.bitrate, hint.sample_rate, hint.length))
}

#[cfg(test)]
pub(super) fn mpeg_sequence(bytes: &[u8]) -> Option<[usize; 3]> {
    mpeg_audio_detector::find_mpeg_frame_sequence(bytes)
}

#[cfg(test)]
pub(super) fn ac3_sequence(bytes: &[u8]) -> bool {
    ac3_detector::has_ac3_frame_sequence(bytes)
}
pub(super) fn read_audio_analysis_from(mut source: impl Read + Seek) -> Result<AudioAnalysis> {
    let mut header = Vec::with_capacity(16);

    // Lecture initiale bornée à 16 octets, indépendamment de l'extension.
    (&mut source).take(16).read_to_end(&mut header)?;

    skip_id3_tag(&mut source, &mut header)?;

    let format = detect_audio_format(&header);
    if matches!(format, AudioFormatResult::NeedMoreData { .. }) && header.len() < 16 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Fichier trop court pour poursuivre la détection",
        ));
    }

    if format == AudioFormatResult::Candidate(AudioFileFormat::Ac3) {
        // Deux tailles maximales AC-3 (3840 octets) et un troisième en-tête
        // tiennent dans 8 Kio. Réutiliser les 16 octets déjà lus.
        let remaining = 8 * 1024 - header.len();
        (&mut source).take(remaining as u64).read_to_end(&mut header)?;
        let format = if ac3_detector::has_ac3_frame_sequence(&header) {
            AudioFormatResult::Detected(AudioFileFormat::Ac3)
        } else { format };
        return Ok(AudioAnalysis { format, codec: AudioCodec::Ac3 });
    }

    // Détecteur partagé (ajouté avec les images SACD, appelé au même endroit qu'en v2).
    if format == AudioFormatResult::Unknown
        && let Some(codec) = crate::source::format::sacd::probe_sacd_image(&mut source, &header)?
    {
        return Ok(AudioAnalysis { format: AudioFormatResult::Detected(AudioFileFormat::SacdIso), codec });
    }

    let search_len = match &format {
        AudioFormatResult::Unknown => Some(64 * 1024),
        // 8 Kio permettent de vérifier trois en-têtes MPEG à débit indexé.
        // Le free format reste candidat : ses longueurs ne sont pas calculées ici.
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
            if mpeg_audio_detector::frame_hint(&header[..4]).is_some() => Some(8 * 1024),
        _ => None,
    };

    if let Some(search_len) = search_len {
        // Les octets déjà lus font partie de la limite, sans relecture du préfixe.
        let remaining = search_len - header.len();
        (&mut source).take(remaining as u64).read_to_end(&mut header)?;
        if let Some(positions) = mpeg_audio_detector::find_mpeg_frame_sequence(&header) {
            // Lire le layer de la suite retenue, pas celui d'un faux candidat précédent.
            let codec = mpeg_audio_detector::detect_mpeg_codec(&header[positions[0]..]);
            return Ok(AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
                codec,
            });
        }
    }

    // Une suite MPEG cohérente a priorité sur cet indice de texte : FF FE
    // peut aussi être le début d'un véritable en-tête Layer I avec CRC.
    if format == AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
        && mpeg_audio_detector::looks_like_utf16le_text(&header)
    {
        return Ok(AudioAnalysis { format: AudioFormatResult::Unknown, codec: AudioCodec::Unknown });
    }

    // Une suite absente ou tronquée ne suffit pas pour confirmer le candidat initial.
    let codec = match &format {
        AudioFormatResult::Detected(AudioFileFormat::Dsf) => {
            let start = source.stream_position()? - header.len() as u64;
            crate::source::format::dsf::read_dsf_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Dff) => {
            let start = source.stream_position()? - header.len() as u64;
            crate::source::format::dff::read_dff_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Wave) => {
            let start = source.stream_position()? - header.len() as u64;
            crate::source::format::wave::read_wave_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Mpeg4)
        | AudioFormatResult::Candidate(AudioFileFormat::Mpeg4) => {
            let start = source.stream_position()? - header.len() as u64;
            crate::source::format::mpeg4::read_mpeg4_codec(&mut source, start)?
        }
        _ => detect_audio_codec(&header),
    };
    Ok(AudioAnalysis { format, codec })
}
