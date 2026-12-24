//! Outil en ligne de commande de Karbon Audio.
//!
//! ```text
//! karbon-audio --list-devices
//! karbon-audio --play <fichier> [--device <id>] [--exclusive] [--seconds N] [--seek S] [--then <fichier>] [--cue mm:ss:ff,…] [--next-at S] [--seek-at S:T] [--track multichannel/N] [--multichannel-dsd pcm|dsd] [--dsd-output native|pcm]
//! karbon-audio --transcode <entrée> <sortie> [--format flac|wav|aac] [--rate N] [--bits N] [--bitrate N]
//! karbon-audio --inspect <fichier>
//! karbon-audio --scan <dossier>
//! ```
//!
//! Avec la fonctionnalité `compare-symphonia` (bancs de développement) :
//!
//! ```text
//! karbon-audio --compare-decoding <dossier> [--per-group N] [--codec flac] [--raw]
//! karbon-audio --compare-ffmpeg <dossier> [--ffmpeg chemin] [--codec ape] [--per-group N]
//!              [--ac3-ffmpeg-compat] [--ffmpeg-args "-core_only 1"]
//! karbon-audio --compare-aac <dossier> [--per-group N]
//! karbon-audio --compare-tags <dossier> [--ffprobe chemin] [--ext flac] [--per-group N]
//! karbon-audio --compare-tag-writing <dossier> --scratch <copies> [--ffprobe chemin] [--ext mp3] [--per-group N]
//! karbon-audio --compare-detection <dossier>      (sonde maison face à Symphonia)
//! karbon-audio --compare-parallel <dossier>       (analyse parallèle)
//! karbon-audio --compare-io <dossier>             (optimisations d'entrées/sorties)
//! karbon-audio --compare-optimizations <dossier>  (optimisations de la sonde)
//! ```

mod player_cli;

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("{}", USAGE);
            ExitCode::from(2)
        }
        Err(error) => {
            eprintln!("Erreur : {error}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "Usage : karbon-audio --list-devices | --play <fichier> | --transcode <entrée> <sortie> \
| --inspect <fichier> | --scan <dossier> (voir la documentation du binaire pour les options)";

/// Exécute la commande ; `Ok(false)` si aucune commande n'est reconnue.
fn run(args: &[String]) -> io::Result<bool> {
    if player_cli::run_player_cli(args)? {
        return Ok(true);
    }
    match args.first().map(String::as_str) {
        Some("--transcode") if args.len() >= 3 => transcode(&args[1..]).map(|()| true),
        Some("--inspect") if args.len() >= 2 => karbon_audio::analyser::inspect_audio_file(&args[1]).map(|()| true),
        Some("--scan") if args.len() >= 2 => karbon_audio::analyser::analyse_audio_directory(&args[1]).map(|()| true),
        #[cfg(feature = "compare-symphonia")]
        Some(command) if command.starts_with("--compare-") => comparisons::run(command, &args[1..]),
        _ => Ok(false),
    }
}

fn transcode(args: &[String]) -> io::Result<()> {
    use karbon_audio::transcoder::{TranscodeContainer, TranscodeOptions, transcode_file};
    let mut options = TranscodeOptions::new(TranscodeContainer::Flac);
    let target = args[1].to_ascii_lowercase();
    if target.ends_with(".wav") {
        options.container = TranscodeContainer::Wav;
    } else if target.ends_with(".aac") {
        options.container = TranscodeContainer::Aac;
    }
    let mut rest = args[2..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--format" => {
                options.container = match rest.next().map(String::as_str) {
                    Some("wav") => TranscodeContainer::Wav,
                    Some("aac") => TranscodeContainer::Aac,
                    _ => TranscodeContainer::Flac,
                }
            }
            "--rate" => options.sample_rate = rest.next().and_then(|value| value.parse().ok()),
            "--bits" => options.bits = rest.next().and_then(|value| value.parse().ok()),
            "--bitrate" => options.bitrate = rest.next().and_then(|value| value.parse().ok()),
            _ => {}
        }
    }
    let started = std::time::Instant::now();
    let report = transcode_file(&args[0], &args[1], options)?;
    println!("{report} en {:.2?}", started.elapsed());
    Ok(())
}

#[cfg(feature = "compare-symphonia")]
mod comparisons {
    use karbon_audio::analyser::{
        AacComparisonOptions, DecodeComparisonOptions, FfmpegComparisonOptions, compare_aac_decoding,
        compare_audio_decoding, compare_audio_detection, compare_io_optimizations, compare_optimizations,
        compare_parallel_detection, compare_tag_writing, compare_tags_with_ffprobe, compare_with_ffmpeg, TagComparisonOptions,
        TagWritingOptions,
    };
    use std::io;

    pub fn run(command: &str, args: &[String]) -> io::Result<bool> {
        let missing = || io::Error::new(io::ErrorKind::InvalidInput, format!("{command} attend un dossier"));
        let mut directory = None;
        let mut rest = args.iter();
        match command {
            "--compare-decoding" => {
                let mut options = DecodeComparisonOptions::default();
                while let Some(arg) = rest.next() {
                    match arg.as_str() {
                        "--per-group" => options.per_group = rest.next().and_then(|value| value.parse().ok()),
                        "--codec" => options.codecs.extend(rest.next().cloned()),
                        "--raw" => options.gapless = false,
                        _ => directory = Some(arg.clone()),
                    }
                }
                compare_audio_decoding(directory.ok_or_else(missing)?, &options)?;
            }
            "--compare-ffmpeg" => {
                let mut options = FfmpegComparisonOptions::default();
                while let Some(arg) = rest.next() {
                    match arg.as_str() {
                        "--ffmpeg" => options.ffmpeg = rest.next().map(std::path::PathBuf::from),
                        "--per-group" => options.per_group = rest.next().and_then(|value| value.parse().ok()),
                        "--codec" => options.codecs.extend(rest.next().cloned()),
                        "--ac3-ffmpeg-compat" => options.ac3_ffmpeg_compat = true,
                        "--ffmpeg-args" => options
                            .input_args
                            .extend(rest.next().into_iter().flat_map(|value| value.split_whitespace().map(String::from))),
                        _ => directory = Some(arg.clone()),
                    }
                }
                compare_with_ffmpeg(directory.ok_or_else(missing)?, &options)?;
            }
            "--compare-aac" => {
                let mut options = AacComparisonOptions::default();
                while let Some(arg) = rest.next() {
                    match arg.as_str() {
                        "--per-group" => options.per_group = rest.next().and_then(|value| value.parse().ok()),
                        _ => directory = Some(arg.clone()),
                    }
                }
                compare_aac_decoding(directory.ok_or_else(missing)?, &options)?;
            }
            "--compare-tags" => {
                let mut options = TagComparisonOptions::default();
                while let Some(arg) = rest.next() {
                    match arg.as_str() {
                        "--ffprobe" => options.ffprobe = rest.next().map(std::path::PathBuf::from),
                        "--per-group" => options.per_group = rest.next().and_then(|value| value.parse().ok()),
                        "--ext" => options.extensions.extend(rest.next().cloned()),
                        _ => directory = Some(arg.clone()),
                    }
                }
                compare_tags_with_ffprobe(directory.ok_or_else(missing)?, &options)?;
            }
            "--compare-tag-writing" => {
                let mut options = TagWritingOptions::default();
                while let Some(arg) = rest.next() {
                    match arg.as_str() {
                        "--scratch" => options.scratch = rest.next().map(std::path::PathBuf::from).unwrap_or_default(),
                        "--ffprobe" => options.ffprobe = rest.next().map(std::path::PathBuf::from),
                        "--per-group" => options.per_group = rest.next().and_then(|value| value.parse().ok()),
                        "--ext" => options.extensions.extend(rest.next().cloned()),
                        _ => directory = Some(arg.clone()),
                    }
                }
                if options.scratch.as_os_str().is_empty() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "--scratch <dossier des copies> requis"));
                }
                compare_tag_writing(directory.ok_or_else(missing)?, &options)?;
            }
            "--compare-detection" => compare_audio_detection(args.first().ok_or_else(missing)?)?,
            "--compare-parallel" => compare_parallel_detection(args.first().ok_or_else(missing)?)?,
            "--compare-io" => compare_io_optimizations(args.first().ok_or_else(missing)?)?,
            "--compare-optimizations" => compare_optimizations(args.first().ok_or_else(missing)?)?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}
