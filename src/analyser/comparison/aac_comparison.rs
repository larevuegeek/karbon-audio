//! Banc temporaire du décodeur AAC maison face à celui de Symphonia (compare-symphonia).
//!
//! Le démultiplexeur isomp4 de Symphonia fournit seul les paquets et l'AudioSpecificConfig
//! (`extra_data`) : le fichier est lu en mémoire et tous ses paquets extraits avant toute mesure.
//! Chaque paquet est décodé par les deux moteurs (sans gapless : comparaison paquet par paquet),
//! puis chaque moteur est chronométré seul, sur les seuls appels `decode(packet)`. Verdict
//! « équivalent » si le rapport signal/écart atteint 90 dB.

use crate::analyser::analyse_audio_file;

use crate::source::format::AudioFormatResult;
use crate::decoder::aac::{AacDecoder, AudioSpecificConfig};
use crate::decoder::{AudioPlanes, PacketDecoder};
use crate::source::format::AudioFileFormat;
use crate::util::collect_audio::collect_audio_files_with_progress;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Cursor};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;

#[derive(Debug, Clone, Default)]
pub struct AacComparisonOptions {
    /// Nombre maximal de fichiers par profil (type, fréquence, canaux), répartis sur la liste.
    pub per_group: Option<usize>,
}

#[derive(Debug, Default)]
struct FileReport {
    group: String,
    packets: usize,
    compared_packets: usize,
    ours_errors: usize,
    theirs_errors: usize,
    /// Paquets refusés par un seul des deux moteurs.
    error_mismatches: usize,
    first_ours_error: Option<String>,
    first_theirs_error: Option<String>,
    ours_frames: u64,
    theirs_frames: u64,
    frame_mismatches: usize,
    compared: u64,
    different: u64,
    max_difference: f64,
    signal_energy: f64,
    error_energy: f64,
    ours_time: Duration,
    theirs_time: Duration,
    sample_rate: u32,
    channels: u16,
    /// Le moteur n'a pas pu s'ouvrir (raison).
    ours_open_error: Option<String>,
    theirs_open_error: Option<String>,
    panic: Option<String>,
    /// Le démultiplexeur isomp4 de Symphonia, seule source des paquets, a échoué.
    container_error: Option<String>,
}

impl FileReport {
    fn snr_db(&self) -> f64 {
        if self.error_energy == 0.0 {
            f64::INFINITY
        } else {
            10.0 * (self.signal_energy / self.error_energy).log10()
        }
    }

    fn verdict(&self) -> &'static str {
        if self.panic.is_some() {
            "panique"
        } else if self.container_error.is_some() {
            "conteneur illisible par isomp4 (hors banc)"
        } else if self.ours_open_error.is_some() {
            "erreur maison (ouverture)"
        } else if self.theirs_open_error.is_some() {
            if self.ours_errors == 0 {
                "Symphonia non pris en charge, maison décodé"
            } else {
                "Symphonia non pris en charge, maison en erreur"
            }
        } else if self.error_mismatches > 0 && self.ours_errors > self.theirs_errors {
            "erreurs maison"
        } else if self.frame_mismatches > 0 {
            "durées différentes"
        } else if self.different == 0 {
            "identique"
        } else if self.snr_db() >= 90.0 {
            "équivalent"
        } else {
            "différent"
        }
    }

    fn audio_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.ours_frames as f64 / f64::from(self.sample_rate)
        }
    }
}

/// Fichier lu en mémoire, paquets AAC de la piste par défaut extraits.
struct Extracted {
    parameters: AudioCodecParameters,
    extra_data: Vec<u8>,
    packets: Vec<Packet>,
}

fn extract(path: &Path) -> Result<Option<Extracted>, String> {
    let bytes = fs::read(path).map_err(|error| format!("lecture : {error}"))?;
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        hint.with_extension(extension);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, source, FormatOptions::default(), MetadataOptions::default())
        .map_err(|error| format!("sonde : {error}"))?;
    let Some(track) = format.default_track(TrackType::Audio) else {
        return Ok(None);
    };
    let Some(parameters) = track.codec_params.as_ref().and_then(|parameters| parameters.audio()) else {
        return Ok(None);
    };
    if parameters.codec != CODEC_ID_AAC {
        return Ok(None);
    }
    let parameters = parameters.clone();
    let track_id = track.id;
    let extra_data = parameters.extra_data.as_deref().unwrap_or_default().to_vec();
    let mut packets = Vec::new();
    loop {
        match format.next_packet() {
            Ok(Some(packet)) if packet.track_id == track_id => packets.push(packet),
            Ok(Some(_)) => {}
            Ok(None) => break,
            // Fin abrupte ou fichier tronqué : les paquets déjà lus suffisent.
            Err(_) => break,
        }
    }
    Ok(Some(Extracted {
        parameters,
        extra_data,
        packets,
    }))
}

fn group_name(extra_data: &[u8]) -> String {
    match AudioSpecificConfig::parse(extra_data) {
        Ok(config) => {
            let profile = match config.object_type {
                1 => "AAC Main",
                2 => "AAC LC",
                4 => "AAC LTP",
                _ => "AAC autre",
            };
            let extension = match (config.sbr, config.ps) {
                (_, true) => " + SBR + PS",
                (true, false) => " + SBR",
                _ => "",
            };
            format!(
                "{profile}{extension} {} Hz, {} can., trame {}",
                config.sample_rate, config.channels, config.frame_length
            )
        }
        Err(_) => "AudioSpecificConfig illisible".to_string(),
    }
}

/// Chronométrage de chaque moteur seul, décodeur neuf, sur tous les paquets déjà en mémoire :
/// aucun ne pâtit du cache occupé par l'autre. Seuls les appels de décodage sont mesurés.
fn time_engines(extracted: &Extracted, report: &mut FileReport) {
    if let Ok(mut ours) = AacDecoder::core_only(&extracted.extra_data) {
        let started = Instant::now();
        for packet in &extracted.packets {
            let _ = ours.decode(&packet.data);
        }
        report.ours_time = started.elapsed();
    }
    let options = AudioDecoderOptions::default().gapless(false);
    if let Ok(mut theirs) = symphonia::default::get_codecs().make_audio_decoder(&extracted.parameters, &options) {
        let started = Instant::now();
        for packet in &extracted.packets {
            let _ = theirs.decode(packet);
        }
        report.theirs_time = started.elapsed();
    }
}

/// Décodage en parallèle des deux moteurs, paquet par paquet, et comparaison (non chronométrée).
fn compare_packets(extracted: &Extracted, report: &mut FileReport) {
    // Symphonia ne décode que le cœur AAC : SBR et PS écartés de la comparaison.
    let mut ours = match AacDecoder::core_only(&extracted.extra_data) {
        Ok(decoder) => decoder,
        Err(error) => {
            report.ours_open_error = Some(error.to_string());
            return;
        }
    };
    let spec = ours.spec();
    report.sample_rate = spec.sample_rate;
    report.channels = spec.channels;
    let channels = usize::from(spec.channels);
    let options = AudioDecoderOptions::default().gapless(false);
    let mut theirs = match symphonia::default::get_codecs().make_audio_decoder(&extracted.parameters, &options) {
        Ok(decoder) => Some(decoder),
        Err(error) => {
            report.theirs_open_error = Some(error.to_string());
            None
        }
    };

    let mut ours_samples: Vec<f32> = Vec::new();
    let mut theirs_samples: Vec<f32> = Vec::new();
    for packet in &extracted.packets {
        report.packets += 1;
        let decoded = ours.decode(&packet.data);
        let ours_ok = match decoded {
            Ok(block) => {
                report.ours_frames += block.frames as u64;
                ours_samples.clear();
                if let AudioPlanes::Float(planes) = block.planes {
                    for frame in 0..block.frames {
                        for plane in &planes[..channels] {
                            ours_samples.push(plane[frame]);
                        }
                    }
                }
                true
            }
            Err(error) => {
                report.ours_errors += 1;
                report.first_ours_error.get_or_insert_with(|| error.to_string());
                false
            }
        };
        let Some(theirs) = theirs.as_mut() else {
            continue;
        };
        let decoded = theirs.decode(packet);
        let theirs_ok = match decoded {
            Ok(buffer) => {
                report.theirs_frames += buffer.frames() as u64;
                buffer.copy_to_vec_interleaved(&mut theirs_samples);
                true
            }
            Err(error) => {
                report.theirs_errors += 1;
                report.first_theirs_error.get_or_insert_with(|| error.to_string());
                false
            }
        };
        if ours_ok != theirs_ok {
            report.error_mismatches += 1;
        }
        if !(ours_ok && theirs_ok) {
            continue;
        }
        report.compared_packets += 1;
        if ours_samples.len() != theirs_samples.len() {
            report.frame_mismatches += 1;
        }
        for (&left, &right) in ours_samples.iter().zip(&theirs_samples) {
            let signal = f64::from(right);
            report.signal_energy += signal * signal;
            report.compared += 1;
            if left != right {
                let difference = f64::from(left) - signal;
                report.error_energy += difference * difference;
                report.max_difference = report.max_difference.max(difference.abs());
                report.different += 1;
            }
        }
    }
}

fn compare_file(path: &Path) -> Option<FileReport> {
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Option<FileReport> {
        let extracted = match extract(path) {
            Ok(Some(extracted)) => extracted,
            Ok(None) => return None,
            Err(error) => {
                return Some(FileReport {
                    group: "illisible par isomp4".to_string(),
                    container_error: Some(error),
                    ..FileReport::default()
                });
            }
        };
        let mut report = FileReport {
            group: group_name(&extracted.extra_data),
            ..FileReport::default()
        };
        compare_packets(&extracted, &mut report);
        time_engines(&extracted, &mut report);
        Some(report)
    }));
    match outcome {
        Ok(report) => report,
        Err(payload) => Some(FileReport {
            group: "panique".to_string(),
            panic: Some(
                payload
                    .downcast_ref::<&str>()
                    .map(|text| text.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_default(),
            ),
            ..FileReport::default()
        }),
    }
}

/// Profil d'un fichier MPEG-4 dont la piste audio par défaut est AAC, sans lire ses paquets.
fn probe_group(path: &Path) -> Option<String> {
    let analysis = analyse_audio_file(path).ok()?;
    if !matches!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::Mpeg4) | AudioFormatResult::Candidate(AudioFileFormat::Mpeg4)
    ) {
        return None;
    }
    let probe = || -> Option<String> {
        let file = fs::File::open(path).ok()?;
        let source = MediaSourceStream::new(Box::new(file), Default::default());
        let format = symphonia::default::get_probe()
            .probe(&Hint::new(), source, FormatOptions::default(), MetadataOptions::default())
            .ok()?;
        let parameters = format.default_track(TrackType::Audio)?.codec_params.as_ref()?.audio()?;
        (parameters.codec == CODEC_ID_AAC).then(|| group_name(parameters.extra_data.as_deref().unwrap_or_default()))
    };
    // Conteneur que Symphonia ne sait pas sonder : comparé quand même, pour le signaler.
    catch_unwind(AssertUnwindSafe(probe))
        .unwrap_or(None)
        .or_else(|| (analysis.codec == crate::source::codec::AudioCodec::Aac).then(|| "illisible par isomp4".to_string()))
}

pub fn compare_aac_decoding(directory: impl AsRef<Path>, options: &AacComparisonOptions) -> io::Result<()> {
    let directory = directory.as_ref();
    let mut paths = Vec::new();
    collect_audio_files_with_progress(directory, &mut paths, &mut |count| {
        if count % 1000 == 0 {
            eprint!("\rRecensement : {count} fichiers");
        }
    })?;
    paths.sort();
    eprintln!("\rRecensement : {} fichiers", paths.len());
    let candidates: Vec<(PathBuf, String)> = paths
        .into_iter()
        .filter_map(|path| probe_group(&path).map(|group| (path, group)))
        .collect();
    let selected = select(candidates, options);
    eprintln!("Fichiers AAC comparés : {}", selected.len());

    let started = Instant::now();
    let mut reports = Vec::new();
    for (index, (path, group)) in selected.iter().enumerate() {
        eprint!("\r[{}/{}] {group:<50}", index + 1, selected.len());
        if let Some(mut report) = compare_file(path) {
            if report.panic.is_some() {
                report.group = group.clone();
            }
            reports.push((path.clone(), report));
        }
    }
    eprintln!("
Durée totale : {:?}", started.elapsed());

    let text = render(directory, options, &reports);
    print!("{}", text.split("\n## Détail").next().unwrap_or(&text));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("logs");
    fs::create_dir_all(&root)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let log = root.join(format!("audio-aac-{stamp}-{}.log", std::process::id()));
    fs::write(&log, &text)?;
    println!("Rapport : {}", log.display());
    Ok(())
}

/// Limite par profil, répartie régulièrement sur la liste triée.
fn select(candidates: Vec<(PathBuf, String)>, options: &AacComparisonOptions) -> Vec<(PathBuf, String)> {
    let Some(limit) = options.per_group else {
        return candidates;
    };
    let mut groups: BTreeMap<String, Vec<(PathBuf, String)>> = BTreeMap::new();
    for entry in candidates {
        groups.entry(entry.1.clone()).or_default().push(entry);
    }
    let mut selected = Vec::new();
    for (_, entries) in groups {
        let total = entries.len();
        if total <= limit {
            selected.extend(entries);
        } else {
            selected.extend((0..limit).map(|index| entries[index * total / limit].clone()));
        }
    }
    selected
}

#[derive(Default)]
struct Totals {
    files: usize,
    verdicts: BTreeMap<&'static str, usize>,
    ours_time: Duration,
    theirs_time: Duration,
    audio_seconds: f64,
    worst_snr: Option<f64>,
}

fn speed(seconds: f64, time: Duration) -> f64 {
    if time.is_zero() { 0.0 } else { seconds / time.as_secs_f64() }
}

fn render(directory: &Path, options: &AacComparisonOptions, reports: &[(PathBuf, FileReport)]) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "# Comparaison du décodage AAC maison / Symphonia\n");
    let _ = writeln!(text, "Dossier : {}", directory.display());
    let _ = writeln!(text, "Options : {options:?}, gapless désactivé, décodage seul chronométré\n");
    let mut groups: BTreeMap<&str, Totals> = BTreeMap::new();
    let mut all = Totals::default();
    for (_, report) in reports {
        for totals in [groups.entry(&report.group).or_default(), &mut all] {
            totals.files += 1;
            *totals.verdicts.entry(report.verdict()).or_default() += 1;
            // Vitesse comparée sur les seuls fichiers décodés par les deux moteurs.
            if report.theirs_open_error.is_none() && report.ours_open_error.is_none() && report.panic.is_none() {
                totals.ours_time += report.ours_time;
                totals.theirs_time += report.theirs_time;
                totals.audio_seconds += report.audio_seconds();
                if report.compared > 0 {
                    let snr = report.snr_db();
                    totals.worst_snr = Some(totals.worst_snr.map_or(snr, |worst: f64| worst.min(snr)));
                }
            }
        }
    }
    let _ = writeln!(text, "## Bilan par profil\n");
    for (group, totals) in groups.iter().map(|(group, totals)| (*group, totals)).chain([("TOTAL", &all)]) {
        let ratio = if totals.ours_time.is_zero() {
            0.0
        } else {
            totals.theirs_time.as_secs_f64() / totals.ours_time.as_secs_f64()
        };
        let _ = writeln!(
            text,
            "{group} : {} fichiers, {:?}\n    pire SNR : {}\n    maison {:.2?} ({:.0}× temps réel), Symphonia {:.2?} ({:.0}× temps réel) : maison {ratio:.2}× plus rapide",
            totals.files,
            totals.verdicts,
            totals.worst_snr.map_or("sans objet".to_string(), |snr| format!("{snr:.1} dB")),
            totals.ours_time,
            speed(totals.audio_seconds, totals.ours_time),
            totals.theirs_time,
            speed(totals.audio_seconds, totals.theirs_time),
        );
    }

    let _ = writeln!(text, "\n## Écarts\n");
    for (path, report) in reports {
        let verdict = report.verdict();
        if (verdict == "identique" || verdict == "équivalent") && report.ours_errors == 0 && report.theirs_errors == 0 {
            continue;
        }
        let _ = writeln!(text, "{verdict} : {}\n    {report:?}\n    SNR {:.1} dB", path.display(), report.snr_db());
    }

    let _ = writeln!(text, "\n## Détail\n");
    for (path, report) in reports {
        let _ = writeln!(
            text,
            "{} | {} | {} | paquets {} (erreurs maison {}, Symphonia {}) | trames {}/{} | max {:.3e} | SNR {:.1} dB | maison {:.2?} | Symphonia {:.2?}",
            report.verdict(),
            report.group,
            path.display(),
            report.packets,
            report.ours_errors,
            report.theirs_errors,
            report.ours_frames,
            report.theirs_frames,
            report.max_difference,
            report.snr_db(),
            report.ours_time,
            report.theirs_time,
        );
    }
    text
}
