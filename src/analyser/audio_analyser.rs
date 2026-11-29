use crate::source::codec::{AudioCodec, detect_audio_codec};
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
use crate::source::{codec, format};
use crate::tags::id3_detector::skip_id3_tag;
use crate::util::collect_audio::collect_audio_files_with_progress;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Result, Seek};
use std::path::Path;
use std::time::Instant;

#[cfg(test)]
#[path = "tests/audio_analyser_tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub struct AudioAnalysis {
    pub format: AudioFormatResult,
    pub codec: AudioCodec,
}

pub fn analyse_audio_file(path: impl AsRef<Path>) -> Result<AudioAnalysis> {
    let file: File = File::open(path)?;
    read_audio_analysis_from(file)
}

pub fn read_audio_file(path: impl AsRef<Path>) -> Result<AudioFormatResult> {
    let file = File::open(path)?;
    read_audio_format_from(file)
}

// Même lecture pour l'analyse normale et la mesure temporaire des octets lus.
pub(crate) fn read_audio_format_from(
    source: impl Read + Seek,
) -> Result<AudioFormatResult> {
    Ok(read_audio_analysis_from(source)?.format)
}

fn extend_probe(source: &mut impl Read, header: &mut Vec<u8>, target_len: usize) -> Result<()> {
    if target_len < header.len() || target_len > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Fenêtre de lecture invalide",
        ));
    }
    let mut filled = header.len();
    header.resize(target_len, 0);
    while filled < target_len {
        match source.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                header.truncate(filled);
                return Err(error);
            }
        }
    }
    header.truncate(filled);
    Ok(())
}

// Lecture commune : le résultat complet permet de conserver le codec du bon en-tête.
pub(crate) fn read_audio_analysis_from(
    mut source: impl Read + Seek,
) -> Result<AudioAnalysis> {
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

    if format == AudioFormatResult::Candidate(AudioFileFormat::RawAac) {
        // Trois trames ADTS (au plus 8191 octets chacune en théorie, quelques centaines en
        // pratique) : la fenêtre de 8 Kio suffit dans les cas courants.
        extend_probe(&mut source, &mut header, 8 * 1024)?;
        let format = if format::raw_aac::has_adts_sequence(&header) {
            AudioFormatResult::Detected(AudioFileFormat::RawAac)
        } else {
            format
        };
        return Ok(AudioAnalysis {
            format,
            codec: AudioCodec::Aac,
        });
    }

    if format == AudioFormatResult::Candidate(AudioFileFormat::Ac3) {
        // Deux tailles maximales AC-3 (3840 octets) et un troisième en-tête
        // tiennent dans 8 Kio. Réutiliser les 16 octets déjà lus.
        extend_probe(&mut source, &mut header, 8 * 1024)?;
        let format = if codec::ac3::has_ac3_frame_sequence(&header) {
            AudioFormatResult::Detected(AudioFileFormat::Ac3)
        } else {
            format
        };
        return Ok(AudioAnalysis {
            format,
            codec: AudioCodec::Ac3,
        });
    }

    if format == AudioFormatResult::Unknown
        && let Some(codec) = format::sacd::probe_sacd_image(&mut source, &header)?
    {
        return Ok(AudioAnalysis { format: AudioFormatResult::Detected(AudioFileFormat::SacdIso), codec });
    }

    let search_len = match &format {
        AudioFormatResult::Unknown => Some(64 * 1024),
        // 8 Kio permettent de vérifier trois en-têtes MPEG à débit indexé.
        // Le free format reste candidat : ses longueurs ne sont pas calculées ici.
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
            if codec::mpeg_audio::frame_hint(&header[..4]).is_some() =>
        {
            Some(8 * 1024)
        }
        _ => None,
    };

    if let Some(search_len) = search_len {
        // Les octets déjà lus font partie de la limite, sans relecture du préfixe.
        extend_probe(&mut source, &mut header, search_len)?;
        // Trames FLAC sans en-tête : au début du fichier (octets parasites tolérés sur 4 Kio),
        // ou après une signature fLaC aux métadonnées défectueuses. Plus loin, ce sont des
        // fragments FLAC rangés dans autre chose (archives RAR, recettes ReScene .srr…).
        let raw_flac = format::flac::find_raw_flac_frames(&header)
            .is_some_and(|position| position <= 4096 || header.starts_with(b"fLaC"));
        // E-AC-3 brut : trois en-têtes cohérents dès le début (jamais sur un seul en-tête).
        if format == AudioFormatResult::Unknown && codec::ac3::has_eac3_frame_sequence(&header) {
            return Ok(AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::Eac3),
                codec: AudioCodec::Eac3,
            });
        }
        if format == AudioFormatResult::Unknown && raw_flac {
            return Ok(AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::RawFlac),
                codec: AudioCodec::Flac,
            });
        }
        if let Some(positions) = codec::mpeg_audio::find_mpeg_frame_sequence(&header) {
            // Lire le layer de la suite retenue, pas celui d'un faux candidat précédent.
            let codec = codec::mpeg_audio::detect_mpeg_codec(&header[positions[0]..]);
            return Ok(AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
                codec,
            });
        }
    }

    // Une suite MPEG cohérente a priorité sur cet indice de texte : FF FE
    // peut aussi être le début d'un véritable en-tête Layer I avec CRC.
    if format == AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
        && codec::mpeg_audio::looks_like_utf16le_text(&header)
    {
        return Ok(AudioAnalysis {
            format: AudioFormatResult::Unknown,
            codec: AudioCodec::Unknown,
        });
    }

    // Une suite absente ou tronquée ne suffit pas pour confirmer le candidat initial.
    let codec = match &format {
        AudioFormatResult::Detected(AudioFileFormat::Aiff) => {
            let start = source.stream_position()? - header.len() as u64;
            format::aiff::read_aiff_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Asf) => {
            let start = source.stream_position()? - header.len() as u64;
            format::asf::read_asf_codec(&mut source, start)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Ogg) => {
            let start = source.stream_position()? - header.len() as u64;
            format::ogg::read_ogg_codec(&mut source, start)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Dsf) => {
            let start = source.stream_position()? - header.len() as u64;
            format::dsf::read_dsf_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Dff) => {
            let start = source.stream_position()? - header.len() as u64;
            format::dff::read_dff_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Wave) => {
            let start = source.stream_position()? - header.len() as u64;
            format::wave::read_wave_codec(&mut source, start, &header)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Matroska) => {
            let start = source.stream_position()? - header.len() as u64;
            format::matroska::read_matroska_codec(&mut source, start)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Caf) => {
            let start = source.stream_position()? - header.len() as u64;
            format::caf::read_caf_codec(&mut source, start)?
        }
        AudioFormatResult::Detected(AudioFileFormat::W64) => {
            let start = source.stream_position()? - header.len() as u64;
            format::w64::read_w64_codec(&mut source, start)?
        }
        AudioFormatResult::Detected(AudioFileFormat::Mpeg4)
        | AudioFormatResult::Candidate(AudioFileFormat::Mpeg4) => {
            let start = source.stream_position()? - header.len() as u64;
            format::mpeg4::read_mpeg4_codec(&mut source, start)?
        }
        _ => detect_audio_codec(&header),
    };
    Ok(AudioAnalysis { format, codec })
}


pub fn analyse_audio_directory(directory: impl AsRef<Path>) -> Result<()> {
    let directory = directory.as_ref();
    let mut paths = Vec::new();
    let mut extension_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut results = Vec::new();
    let mut detected = 0;
    let mut candidates = 0;
    let mut unknown = 0;
    let mut errors = 0;

    // Le temps inclut le parcours des dossiers et la détection des fichiers.
    let start = Instant::now();
    collect_audio_files_with_progress(directory, &mut paths, &mut |_| {})?;

    for path in &paths {
        
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .filter(|extension| !extension.is_empty())
            .unwrap_or_else(|| "(sans extension)".to_string());

        *extension_counts.entry(extension).or_insert(0) += 1;

        // Analyser aussi les extensions inconnues : seul le contenu décide.
        let result = analyse_audio_file(path);
        match &result {
            Ok(analysis) => match &analysis.format {
                AudioFormatResult::Detected(_) => detected += 1,
                AudioFormatResult::Candidate(_) => candidates += 1,
                AudioFormatResult::Unknown => unknown += 1,
                AudioFormatResult::NeedMoreData { .. } => errors += 1,
            },
            Err(_) => errors += 1,
        }
        results.push(result);
    }

    let elapsed = start.elapsed();

    // Affichage après la mesure ; une erreur de fichier n'arrête pas les suivants.
    println!("Dossier : {}", directory.display());
    for (path, result) in paths.iter().zip(&results) {
        match result {
            Ok(result) => println!("{} : {:?}", path.display(), result),
            Err(error) => println!("{} : erreur : {}", path.display(), error),
        }
    }

    println!("\nFichiers par extension :");
    for (extension, count) in extension_counts {
        println!("  {} : {}", extension, count);
    }
    println!("\nTotal : {} fichiers", paths.len());
    println!(
        "Détectés : {detected}, candidats : {candidates}, inconnus : {unknown}, erreurs : {errors}"
    );
    println!("Durée du parcours et de la détection : {elapsed:?}");

    Ok(())
}
