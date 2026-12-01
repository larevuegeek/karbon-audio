//! Transcodage de vrais fichiers de chaque groupe format/codec reconnu par la sonde (test ignoré).
//!
//! `TRANSCODE_CORPUS_DIRS` : dossiers séparés par `;` ; `TRANSCODE_PER_GROUP` : fichiers par
//! groupe (3 par défaut) ; `TRANSCODE_OUT_DIR` : garde les FLAC produits (contrôle externe).
//!
//! Pour chaque fichier, la sortie FLAC (et WAVE) relue par nos décodeurs est comparée en
//! parallèle au décodage direct de la source :
//! - source entière, même profondeur : identique au bit près ;
//! - source entière, réduite à 16 bits : dither TPDF, écart ≤ 1,5 LSB ;
//! - source flottante ou DSD (→ 24 bits) : écart ≤ 1,5 LSB après écrêtage ;
//! - rééchantillonnage à 48 kHz : durée conservée à ±2 trames.

use super::*;
use crate::analyser::analyse_audio_file;
use crate::source::format::AudioFormatResult;
use crate::util::collect_audio::collect_audio_files_with_progress;
use crate::decoder::flac::FlacDecoder;
use crate::decoder::pcm::PcmDecoder;
use crate::decoder::{DecoderOptions, open_audio_decoder};
use crate::source::format::wave::read_wave_layout;
use crate::transcoder::DsdPcmDecoder;
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Flux d'échantillons exprimés en LSB de la profondeur de sortie, canal par canal.
struct Samples {
    decoder: Box<dyn AudioDecoder>,
    /// Facteur vers les LSB de sortie (entier : 2^(sortie − source), flottant : 2^(sortie − 1)).
    scale: f64,
    queues: Vec<VecDeque<f64>>,
    ended: bool,
}

impl Samples {
    fn new(decoder: Box<dyn AudioDecoder>, output_bits: u8) -> Self {
        let spec = decoder.spec();
        let scale = match spec.format {
            SampleFormat::Int { bits } => 2f64.powi(i32::from(output_bits) - i32::from(bits)),
            _ => 2f64.powi(i32::from(output_bits) - 1),
        };
        Self {
            queues: vec![VecDeque::new(); usize::from(spec.channels)],
            decoder,
            scale,
            ended: false,
        }
    }

    /// Remplit jusqu'à `wanted` échantillons par canal ; faux si le flux est fini et vide.
    fn fill(&mut self, wanted: usize) -> io::Result<bool> {
        while !self.ended && self.queues[0].len() < wanted {
            match self.decoder.next_block()? {
                None => self.ended = true,
                Some(block) => {
                    for (channel, queue) in self.queues.iter_mut().enumerate() {
                        if let Some(plane) = block.int_plane(channel) {
                            queue.extend(plane.iter().map(|&value| f64::from(value) * self.scale));
                        } else if let Some(plane) = block.float_plane(channel) {
                            queue.extend(plane.iter().map(|&value| f64::from(value) * self.scale));
                        } else {
                            return Err(io::Error::other("bloc ni entier ni flottant"));
                        }
                    }
                }
            }
        }
        Ok(!self.queues[0].is_empty())
    }
}

#[derive(Default)]
struct Comparison {
    reference_frames: u64,
    output_frames: u64,
    max_error: f64,
}

/// Compare deux flux trame à trame ; les valeurs de référence sont écrêtées à la plage de sortie.
fn compare(reference: &mut Samples, output: &mut Samples, bits: u8) -> io::Result<Comparison> {
    const CHUNK: usize = 8192;
    let low = -(2f64.powi(i32::from(bits) - 1));
    let high = 2f64.powi(i32::from(bits) - 1) - 1.0;
    let mut result = Comparison::default();
    loop {
        let more_reference = reference.fill(CHUNK)?;
        let more_output = output.fill(CHUNK)?;
        if !more_reference || !more_output {
            // L'un des flux est fini : le reste de l'autre n'est que compté.
            while reference.fill(CHUNK)? {
                result.reference_frames += reference.queues[0].len() as u64;
                reference.queues.iter_mut().for_each(VecDeque::clear);
            }
            while output.fill(CHUNK)? {
                result.output_frames += output.queues[0].len() as u64;
                output.queues.iter_mut().for_each(VecDeque::clear);
            }
            return Ok(result);
        }
        let count = reference.queues[0].len().min(output.queues[0].len());
        for (expected, actual) in reference.queues.iter_mut().zip(output.queues.iter_mut()) {
            for (wanted, got) in expected.drain(..count).zip(actual.drain(..count)) {
                result.max_error = result.max_error.max((wanted.clamp(low, high) - got).abs());
            }
        }
        result.reference_frames += count as u64;
        result.output_frames += count as u64;
    }
}

/// Décodeur de la source tel que le transcodeur le voit (DSD → PCM flottant 88,2 kHz).
fn source_decoder(path: &Path) -> io::Result<Box<dyn AudioDecoder>> {
    let decoder = open_audio_decoder(path, DecoderOptions::default())?;
    Ok(match decoder.spec().format {
        SampleFormat::Dsd => Box::new(DsdPcmDecoder::new(decoder, 88_200)?),
        _ => decoder,
    })
}

/// Transcode `path` dans `target` ; renvoie la profondeur de sortie.
fn transcode_to(path: &Path, target: &Path, options: TranscodeOptions) -> io::Result<u8> {
    let decoder = open_audio_decoder(path, DecoderOptions::default())?;
    let mut transcoder = Transcoder::new(decoder, options)?;
    let mut file = BufWriter::new(File::create(target)?);
    io::copy(&mut transcoder, &mut file)?;
    if let Some((offset, header)) = transcoder.final_header() {
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&header)?;
    }
    file.flush()?;
    Ok(transcoder.bits())
}

fn open_output(target: &Path, container: TranscodeContainer) -> io::Result<Box<dyn AudioDecoder>> {
    let file = Box::new(BufReader::new(File::open(target)?));
    Ok(match container {
        TranscodeContainer::Flac => Box::new(FlacDecoder::from_source(file)?),
        TranscodeContainer::Wav => {
            let mut file = file;
            let layout = read_wave_layout(&mut file)?;
            Box::new(PcmDecoder::new(file, layout)?)
        }
        TranscodeContainer::Aac => crate::decoder::open_audio_decoder_from(file, crate::decoder::DecoderOptions::default())?,
    })
}

/// Un cas de transcodage : erreur lisible ou résumé.
fn check(path: &Path, target: &Path, options: TranscodeOptions) -> Result<String, String> {
    let bits = transcode_to(path, target, options).map_err(|error| format!("transcodage : {error}"))?;
    let source = source_decoder(path).map_err(|error| format!("source : {error}"))?;
    let source_spec = source.spec();
    let output = open_output(target, options.container).map_err(|error| format!("relecture : {error}"))?;
    let output_spec = output.spec();
    if output_spec.channels != source_spec.channels {
        return Err(format!("{} canaux au lieu de {}", output_spec.channels, source_spec.channels));
    }
    let mut reference = Samples::new(source, bits);
    let mut produced = Samples::new(output, bits);
    if let Some(rate) = options.sample_rate.filter(|&rate| rate != source_spec.sample_rate) {
        // Rééchantillonné : seule la durée est vérifiée.
        let compared = compare(&mut reference, &mut produced, bits).map_err(|error| error.to_string())?;
        let expected = compared.reference_frames * u64::from(rate) / u64::from(source_spec.sample_rate);
        if compared.output_frames.abs_diff(expected) > 2 {
            return Err(format!("{} trames au lieu de {expected}", compared.output_frames));
        }
        return Ok(format!("{rate} Hz, {} trames", compared.output_frames));
    }
    let compared = compare(&mut reference, &mut produced, bits).map_err(|error| error.to_string())?;
    if compared.output_frames != compared.reference_frames {
        return Err(format!("{} trames au lieu de {}", compared.output_frames, compared.reference_frames));
    }
    let exact = matches!(source_spec.format, SampleFormat::Int { bits: source_bits } if source_bits <= bits);
    let tolerance = if exact { 0.0 } else { 1.5 };
    if compared.max_error > tolerance {
        return Err(format!("écart max {:.3} LSB (tolérance {tolerance})", compared.max_error));
    }
    Ok(format!(
        "{bits} bits, {} trames, écart max {:.2} LSB{}",
        compared.output_frames,
        compared.max_error,
        if exact { " (bit-perfect)" } else { "" }
    ))
}

/// Vrai si la source se décode jusqu'au bout sans erreur.
fn decodes_fully(path: &Path) -> bool {
    let Ok(mut decoder) = open_audio_decoder(path, DecoderOptions::default()) else { return false };
    loop {
        match decoder.next_block() {
            Ok(Some(_)) => {}
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

#[test]
#[ignore = "corpus réel : TRANSCODE_CORPUS_DIRS=dossier1;dossier2"]
fn transcodes_every_detected_format() {
    let Ok(directories) = std::env::var("TRANSCODE_CORPUS_DIRS") else {
        eprintln!("TRANSCODE_CORPUS_DIRS absent : rien à faire");
        return;
    };
    let per_group: usize = std::env::var("TRANSCODE_PER_GROUP").ok().and_then(|value| value.parse().ok()).unwrap_or(3);
    let keep = std::env::var("TRANSCODE_OUT_DIR").ok().map(PathBuf::from);
    let work = keep.clone().unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&work).unwrap();

    let mut groups: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for directory in directories.split(';').filter(|value| !value.is_empty()) {
        let mut paths = Vec::new();
        collect_audio_files_with_progress(Path::new(directory), &mut paths, &mut |_| {}).unwrap();
        paths.sort();
        for path in paths {
            let Ok(analysis) = analyse_audio_file(&path) else { continue };
            let format = match analysis.format {
                AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
                _ => continue,
            };
            groups.entry(format!("{format:?}/{:?}", analysis.codec)).or_default().push(path);
        }
    }

    let mut failures = Vec::new();
    let mut checked = 0;
    for (group, entries) in &groups {
        let limit = per_group.min(entries.len());
        for index in 0..limit {
            let path = &entries[index * entries.len() / limit];
            let stem = format!("{}-{index}", group.replace('/', "_"));
            let cases = [
                ("flac", TranscodeOptions::new(TranscodeContainer::Flac)),
                ("wav", TranscodeOptions::new(TranscodeContainer::Wav)),
                ("16 bits", TranscodeOptions { bits: Some(16), ..TranscodeOptions::new(TranscodeContainer::Flac) }),
                ("48 kHz", TranscodeOptions { sample_rate: Some(48_000), ..TranscodeOptions::new(TranscodeContainer::Flac) }),
            ];
            for (label, options) in cases {
                let extension = if options.container == TranscodeContainer::Wav { "wav" } else { "flac" };
                let target = work.join(format!("{stem}-{}.{extension}", label.replace(' ', "")));
                let outcome = check(path, &target, options);
                checked += 1;
                match &outcome {
                    Ok(summary) => eprintln!("ok   {group:<22} {label:<8} {summary} — {}", path.display()),
                    // Source elle-même indécodable (fichier tronqué, en-tête seul) : pas un
                    // défaut du transcodage.
                    Err(error) if !decodes_fully(path) => {
                        eprintln!("illisible {group:<22} {label:<8} {error} — {}", path.display());
                    }
                    Err(error) => {
                        eprintln!("ÉCHEC {group:<22} {label:<8} {error} — {}", path.display());
                        failures.push(format!("{group} {label} {} : {error}", path.display()));
                    }
                }
                // Seul le FLAC à la profondeur d'origine est gardé pour le contrôle externe.
                if keep.is_none() || label != "flac" {
                    let _ = std::fs::remove_file(&target);
                }
            }
        }
    }
    eprintln!("{} groupes, {checked} transcodages, {} échecs", groups.len(), failures.len());
    assert!(failures.is_empty(), "{failures:#?}");
}
