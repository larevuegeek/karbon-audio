//! Comparaison temporaire du décodage maison avec Symphonia (fonctionnalité compare-symphonia).
//!
//! Chaque fichier est décodé par les deux moteurs en parallèle, bloc par bloc, sans tout garder
//! en mémoire. Sans perte : égalité exacte exigée, sur des entiers alignés à gauche sur 32 bits.
//! Avec perte : écart maximal et rapport signal/écart (SNR), les deux décodeurs flottants
//! n'arrondissant pas leurs calculs à l'identique. Le fichier est d'abord chargé en mémoire,
//! hors chronomètre, et les deux moteurs lisent la même copie : le temps mesure le décodage
//! seul, sans l'avantage du cache système pour le second lecteur. Au-delà de 1,5 Gio, chaque
//! moteur relit le fichier. Conversions et comparaisons sont exclues des temps.

use crate::analyser::analyse_audio_file;

use crate::source::codec::AudioCodec;

use crate::source::format::AudioFormatResult;
use crate::decoder::md5::Md5;
use crate::decoder::{
    AudioPlanes, DecoderOptions, ReadSeek, SampleFormat, open_audio_decoder_from,
};
use crate::source::codec::flac::parse_flac_stream_info;
use crate::source::format::flac::read_flac_metadata;
use crate::util::collect_audio::collect_audio_files_with_progress;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Cursor, SeekFrom};
use std::sync::Arc;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Taille maximale chargée en mémoire pour une mesure sans entrée/sortie.
const MEMORY_LIMIT: u64 = 1536 << 20;

#[derive(Debug, Clone)]
pub struct DecodeComparisonOptions {
    /// Nombre maximal de fichiers par couple format/codec, répartis sur la liste triée.
    pub per_group: Option<usize>,
    /// Ne garder que ces codecs (noms de l'enum, insensibles à la casse).
    pub codecs: Vec<String>,
    pub gapless: bool,
}

impl Default for DecodeComparisonOptions {
    fn default() -> Self {
        Self {
            per_group: None,
            codecs: Vec::new(),
            gapless: true,
        }
    }
}

/// Échantillons normalisés pour comparer deux moteurs.
enum Samples {
    /// Entiers alignés à gauche sur 32 bits : 16 bits `x` devient `x << 16`.
    Int(Vec<i32>),
    Float(Vec<f32>),
}

#[derive(Debug, Default, Clone)]
struct FileReport {
    group: String,
    ours_frames: u64,
    theirs_frames: u64,
    compared: u64,
    different: u64,
    first_difference: Option<u64>,
    max_difference: f64,
    signal_energy: f64,
    error_energy: f64,
    lossless: bool,
    ours_time: Duration,
    theirs_time: Duration,
    ours_error: Option<String>,
    theirs_error: Option<String>,
    theirs_decode_errors: u64,
    md5: Option<bool>,
    channels: u16,
    sample_rate: u32,
}

impl FileReport {
    fn snr_db(&self) -> f64 {
        if self.error_energy == 0.0 {
            f64::INFINITY
        } else {
            10.0 * (self.signal_energy / self.error_energy).log10()
        }
    }

    /// Verdict : identique (sans perte), équivalent (avec perte, SNR ≥ 90 dB), différent ou erreur.
    fn verdict(&self) -> &'static str {
        if self.ours_error.is_some() && self.theirs_error.is_some() {
            "erreur des deux moteurs"
        } else if self.ours_error.is_some() {
            "erreur maison"
        } else if self.theirs_error.is_some() {
            "erreur Symphonia"
        } else if self.md5 == Some(true)
            && (self.different > 0 || self.ours_frames != self.theirs_frames)
        {
            // L'empreinte de l'encodeur tranche : notre sortie est exacte.
            "différent de Symphonia, MD5 maison juste"
        } else if self.ours_frames != self.theirs_frames {
            "durées différentes"
        } else if self.different == 0 {
            "identique"
        } else if !self.lossless && self.snr_db() >= 90.0 {
            "équivalent"
        } else {
            "différent"
        }
    }
}

struct Lockstep {
    ours: Samples,
    theirs: Samples,
    report: FileReport,
}

impl Lockstep {
    fn compare_available(&mut self) {
        let channels = u64::from(self.report.channels.max(1));
        let compared_before = self.report.compared;
        let count = match (&mut self.ours, &mut self.theirs) {
            (Samples::Int(ours), Samples::Int(theirs)) => {
                let count = ours.len().min(theirs.len());
                for (index, (&left, &right)) in ours[..count].iter().zip(&theirs[..count]).enumerate() {
                    let signal = f64::from(right) / 2_147_483_648.0;
                    self.report.signal_energy += signal * signal;
                    if left != right {
                        let difference = (f64::from(left) - f64::from(right)) / 2_147_483_648.0;
                        self.report.error_energy += difference * difference;
                        self.report.max_difference = self.report.max_difference.max(difference.abs());
                        self.report.different += 1;
                        self.report
                            .first_difference
                            .get_or_insert((compared_before + index as u64) / channels);
                    }
                }
                ours.drain(..count);
                theirs.drain(..count);
                count
            }
            (Samples::Float(ours), Samples::Float(theirs)) => {
                let count = ours.len().min(theirs.len());
                for (index, (&left, &right)) in ours[..count].iter().zip(&theirs[..count]).enumerate() {
                    let signal = f64::from(right);
                    self.report.signal_energy += signal * signal;
                    if left != right {
                        let difference = f64::from(left) - signal;
                        self.report.error_energy += difference * difference;
                        self.report.max_difference = self.report.max_difference.max(difference.abs());
                        self.report.different += 1;
                        self.report
                            .first_difference
                            .get_or_insert((compared_before + index as u64) / channels);
                    }
                }
                ours.drain(..count);
                theirs.drain(..count);
                count
            }
            _ => 0,
        };
        self.report.compared += count as u64;
    }
}

fn push_ours(target: &mut Samples, block: &crate::decoder::AudioBlock<'_>, md5: Option<&mut Md5>, order: &[usize]) {
    let channels = usize::from(block.spec.channels);
    match (target, block.planes) {
        (Samples::Int(target), AudioPlanes::Int(planes)) => {
            let SampleFormat::Int { bits } = block.spec.format else {
                return;
            };
            let shift = 32 - u32::from(bits);
            let width = usize::from(bits).div_ceil(8);
            let start = target.len();
            target.reserve(block.frames * channels);
            let mut bytes = Vec::with_capacity(if md5.is_some() { block.frames * channels * width } else { 0 });
            for frame in 0..block.frames {
                for plane in &planes[..channels] {
                    let value = plane[frame];
                    target.push(value.wrapping_shl(shift));
                    if md5.is_some() {
                        bytes.extend_from_slice(&value.to_le_bytes()[..width]);
                    }
                }
            }
            if let Some(md5) = md5 {
                md5.update(&bytes);
            }
            debug_assert_eq!(target.len() - start, block.frames * channels);
        }
        (Samples::Float(target), AudioPlanes::Float(planes)) => {
            target.reserve(block.frames * channels);
            for frame in 0..block.frames {
                for &channel in &order[..channels] {
                    target.push(planes[channel][frame]);
                }
            }
        }
        // Un entier comparé à un flottant de Symphonia : conversion en flottant normalisé.
        (Samples::Float(target), AudioPlanes::Int(planes)) => {
            let SampleFormat::Int { bits } = block.spec.format else {
                return;
            };
            let scale = 1.0 / (1u64 << (bits - 1)) as f32;
            for frame in 0..block.frames {
                for plane in &planes[..channels] {
                    target.push(plane[frame] as f32 * scale);
                }
            }
        }
        _ => {}
    }
}

fn group_of(path: &Path) -> Option<(String, AudioCodec)> {
    let analysis = analyse_audio_file(path).ok()?;
    let format = match analysis.format {
        AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
        _ => return None,
    };
    if analysis.codec == AudioCodec::Unknown {
        return None;
    }
    Some((format!("{format:?}/{:?}", analysis.codec), analysis.codec))
}

fn is_lossless(codec: &AudioCodec) -> bool {
    matches!(codec, AudioCodec::Flac | AudioCodec::Alac | AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw)
}

fn compare_file(path: &Path, group: String, lossless: bool, gapless: bool) -> FileReport {
    let mut report = FileReport {
        group,
        lossless,
        ..FileReport::default()
    };

    // Copie partagée en mémoire (ou relecture du fichier pour les très gros fichiers).
    let memory: Option<Arc<[u8]>> = match fs::metadata(path) {
        Ok(metadata) if metadata.len() <= MEMORY_LIMIT => fs::read(path).ok().map(Arc::from),
        _ => None,
    };
    let open_ours = || -> io::Result<Box<dyn ReadSeek>> {
        Ok(match &memory {
            Some(data) => Box::new(Cursor::new(data.clone())),
            None => Box::new(File::open(path)?),
        })
    };
    let mut ours = match open_ours().and_then(|source| open_audio_decoder_from(source, DecoderOptions { gapless })) {
        Ok(decoder) => decoder,
        Err(error) => {
            report.ours_error = Some(format!("ouverture : {error}"));
            // Savoir si Symphonia refuse aussi ce fichier : le verdict en dépend.
            if let Err(theirs) = open_symphonia(path, memory.clone(), gapless) {
                report.theirs_error = Some(theirs);
            }
            return report;
        }
    };
    let spec = ours.spec();
    report.channels = spec.channels;
    report.sample_rate = spec.sample_rate;
    // Tous les décodeurs maison rendent l'ordre WAVE, comme Symphonia.
    let order: Vec<usize> = (0..usize::from(spec.channels)).collect();
    let integer = matches!(spec.format, SampleFormat::Int { .. }) && lossless;
    let flac = open_ours().ok().and_then(read_flac_md5);
    let mut md5 = flac.map(|(expected, _)| (expected, Md5::new()));

    let mut theirs = match open_symphonia(path, memory.clone(), gapless) {
        Ok(theirs) => theirs,
        Err(error) => {
            report.theirs_error = Some(error);
            return report;
        }
    };

    let empty = || if integer { Samples::Int(Vec::new()) } else { Samples::Float(Vec::new()) };
    let mut lockstep = Lockstep {
        ours: empty(),
        theirs: empty(),
        report,
    };
    let mut ours_done = false;
    let mut theirs_done = false;
    let mut theirs_buffer_int: Vec<i32> = Vec::new();
    let mut theirs_buffer_float: Vec<f32> = Vec::new();

    while !(ours_done && theirs_done) {
        let ours_pending = match &lockstep.ours {
            Samples::Int(values) => values.len(),
            Samples::Float(values) => values.len(),
        };
        let theirs_pending = match &lockstep.theirs {
            Samples::Int(values) => values.len(),
            Samples::Float(values) => values.len(),
        };
        // Faire avancer le moteur en retard, pour garder peu d'échantillons en attente.
        if !ours_done && (ours_pending <= theirs_pending || theirs_done) {
            let started = Instant::now();
            let block = ours.next_block();
            lockstep.report.ours_time += started.elapsed();
            match block {
                Ok(Some(block)) => {
                    lockstep.report.ours_frames += block.frames as u64;
                    push_ours(&mut lockstep.ours, &block, md5.as_mut().map(|(_, md5)| md5), &order);
                }
                Ok(None) => ours_done = true,
                Err(error) => {
                    lockstep.report.ours_error = Some(format!("décodage : {error}"));
                    ours_done = true;
                }
            }
        } else if !theirs_done {
            let started = Instant::now();
            let decoded = theirs.next(integer, &mut theirs_buffer_int, &mut theirs_buffer_float);
            lockstep.report.theirs_time += started.elapsed();
            match decoded {
                Ok(Some(frames)) => {
                    lockstep.report.theirs_frames += frames as u64;
                    match &mut lockstep.theirs {
                        Samples::Int(values) => values.extend_from_slice(&theirs_buffer_int),
                        Samples::Float(values) => values.extend_from_slice(&theirs_buffer_float),
                    }
                }
                Ok(None) => theirs_done = true,
                Err(error) => {
                    lockstep.report.theirs_error = Some(error);
                    theirs_done = true;
                }
            }
        }
        lockstep.compare_available();
    }
    lockstep.report.theirs_decode_errors = theirs.decode_errors;
    let total = flac.map(|(_, total)| total).unwrap_or(0);
    if let Some((expected, md5)) = md5 {
        // L'empreinte couvre tout le flux : sans objet pour une fixture tronquée.
        if lockstep.report.ours_error.is_none() && lockstep.report.ours_frames == total {
            lockstep.report.md5 = Some(md5.finish() == expected);
        }
    }
    lockstep.report
}

/// MD5 annoncé et nombre total d'échantillons d'un FLAC natif ou Ogg FLAC.
fn read_flac_md5(mut source: Box<dyn ReadSeek>) -> Option<([u8; 16], u64)> {
    let info = match read_flac_metadata(&mut source) {
        Ok(metadata) => metadata.stream_info,
        Err(_) => {
            // Ogg FLAC : STREAMINFO dans le paquet d'identification de la page BOS.
            let mut page = [0u8; 27 + 1 + 51];
            source.seek(SeekFrom::Start(0)).ok()?;
            source.read_exact(&mut page).ok()?;
            if &page[..4] != b"OggS" || page[26] != 1 || page[27] != 51 || !page[28..].starts_with(b"\x7FFLAC") {
                return None;
            }
            parse_flac_stream_info(&page[28 + 17..]).ok()?
        }
    };
    info.has_md5().then_some((info.md5, info.total_samples))
}

struct SymphoniaDecoder {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    track: u32,
    decode_errors: u64,
}

fn open_symphonia(path: &Path, memory: Option<Arc<[u8]>>, gapless: bool) -> Result<SymphoniaDecoder, String> {
    let source = match memory {
        Some(data) => MediaSourceStream::new(Box::new(Cursor::new(data)), Default::default()),
        None => {
            let file = File::open(path).map_err(|error| format!("ouverture : {error}"))?;
            MediaSourceStream::new(Box::new(file), Default::default())
        }
    };
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        hint.with_extension(extension);
    }
    let format = symphonia::default::get_probe()
        .probe(&hint, source, FormatOptions::default(), MetadataOptions::default())
        .map_err(|error| format!("sonde : {error}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| "aucune piste audio".to_string())?;
    let parameters = track
        .codec_params
        .as_ref()
        .and_then(|parameters| parameters.audio())
        .ok_or_else(|| "paramètres de codec absents".to_string())?;
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(parameters, &AudioDecoderOptions::default().gapless(gapless))
        .map_err(|error| format!("décodeur : {error}"))?;
    let track = track.id;
    Ok(SymphoniaDecoder {
        format,
        decoder,
        track,
        decode_errors: 0,
    })
}

impl SymphoniaDecoder {
    fn next(&mut self, integer: bool, ints: &mut Vec<i32>, floats: &mut Vec<f32>) -> Result<Option<usize>, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                Err(SymphoniaError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(error) => return Err(format!("lecture : {error}")),
            };
            if packet.track_id != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(buffer) => {
                    if integer {
                        buffer.copy_to_vec_interleaved(ints);
                    } else {
                        buffer.copy_to_vec_interleaved(floats);
                    }
                    return Ok(Some(buffer.frames()));
                }
                // Comme l'exemple officiel : une erreur de décodage n'arrête pas le flux.
                Err(SymphoniaError::DecodeError(_)) => self.decode_errors += 1,
                Err(error) => return Err(format!("décodage : {error}")),
            }
        }
    }
}

fn select(paths: Vec<(PathBuf, String, AudioCodec)>, options: &DecodeComparisonOptions) -> Vec<(PathBuf, String, AudioCodec)> {
    let mut groups: BTreeMap<String, Vec<(PathBuf, String, AudioCodec)>> = BTreeMap::new();
    for entry in paths {
        let codec_name = format!("{:?}", entry.2).to_ascii_lowercase();
        if !options.codecs.is_empty() && !options.codecs.iter().any(|codec| codec.eq_ignore_ascii_case(&codec_name)) {
            continue;
        }
        groups.entry(entry.1.clone()).or_default().push(entry);
    }
    let mut selected = Vec::new();
    for (_, entries) in groups {
        match options.per_group {
            Some(limit) if entries.len() > limit => {
                // Répartition régulière sur la liste triée, pour couvrir plusieurs albums.
                let total = entries.len();
                for index in 0..limit {
                    selected.push(entries[index * total / limit].clone());
                }
            }
            _ => selected.extend(entries),
        }
    }
    selected
}

pub fn compare_audio_decoding(
    directory: impl AsRef<Path>,
    options: &DecodeComparisonOptions,
) -> io::Result<()> {
    let directory = directory.as_ref();
    let mut paths = Vec::new();
    collect_audio_files_with_progress(directory, &mut paths, &mut |count| {
        if count % 1000 == 0 {
            eprint!("\rRecensement : {count} fichiers");
        }
    })?;
    paths.sort();
    eprintln!("\rRecensement : {} fichiers", paths.len());

    let classified: Vec<_> = paths
        .into_iter()
        .filter_map(|path| group_of(&path).map(|(group, codec)| (path, group, codec)))
        .collect();
    let selected = select(classified, options);
    eprintln!("Fichiers comparés : {}", selected.len());

    let mut reports = Vec::with_capacity(selected.len());
    let started = Instant::now();
    for (index, (path, group, codec)) in selected.iter().enumerate() {
        eprint!("\r[{}/{}] {:<60}", index + 1, selected.len(), group);
        let report = compare_file(path, group.clone(), is_lossless(codec), options.gapless);
        reports.push((path.clone(), report));
    }
    eprintln!("\nDurée totale : {:?}", started.elapsed());

    let text = render(directory, options, &reports);
    print!("{}", summary_only(&text));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("logs");
    fs::create_dir_all(&root)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let log = root.join(format!("audio-decoding-{stamp}-{}.log", std::process::id()));
    fs::write(&log, &text)?;
    println!("Rapport : {}", log.display());
    Ok(())
}

fn summary_only(text: &str) -> &str {
    text.split("\n## Détail").next().unwrap_or(text)
}

#[derive(Default)]
struct GroupTotals {
    files: usize,
    verdicts: BTreeMap<&'static str, usize>,
    ours_time: Duration,
    theirs_time: Duration,
    audio_seconds: f64,
    md5_ok: usize,
    md5_bad: usize,
    worst_snr: f64,
}

fn render(directory: &Path, options: &DecodeComparisonOptions, reports: &[(PathBuf, FileReport)]) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "# Comparaison du décodage maison / Symphonia\n");
    let _ = writeln!(text, "Dossier : {}", directory.display());
    let _ = writeln!(text, "Options : {options:?}\n");
    let mut groups: BTreeMap<&str, GroupTotals> = BTreeMap::new();
    for (_, report) in reports {
        let totals = groups.entry(&report.group).or_default();
        if totals.files == 0 {
            totals.worst_snr = f64::INFINITY;
        }
        totals.files += 1;
        *totals.verdicts.entry(report.verdict()).or_default() += 1;
        if report.ours_error.is_none() && report.theirs_error.is_none() {
            totals.ours_time += report.ours_time;
            totals.theirs_time += report.theirs_time;
            if report.sample_rate > 0 {
                totals.audio_seconds += report.ours_frames as f64 / f64::from(report.sample_rate);
            }
            totals.worst_snr = totals.worst_snr.min(report.snr_db());
        }
        match report.md5 {
            Some(true) => totals.md5_ok += 1,
            Some(false) => totals.md5_bad += 1,
            None => {}
        }
    }
    let _ = writeln!(text, "## Bilan par format/codec\n");
    let mut all_ours = Duration::ZERO;
    let mut all_theirs = Duration::ZERO;
    for (group, totals) in &groups {
        all_ours += totals.ours_time;
        all_theirs += totals.theirs_time;
        let speed = |time: Duration| {
            if time.is_zero() { 0.0 } else { totals.audio_seconds / time.as_secs_f64() }
        };
        let ratio = if totals.ours_time.is_zero() {
            0.0
        } else {
            totals.theirs_time.as_secs_f64() / totals.ours_time.as_secs_f64()
        };
        let _ = writeln!(
            text,
            "{group} : {} fichiers, {:?}\n    maison {:.2?} ({:.0}× temps réel), Symphonia {:.2?} ({:.0}× temps réel), maison {ratio:.2}× plus rapide\n    MD5 FLAC justes : {}, faux : {}, pire SNR : {:.1} dB",
            totals.files,
            totals.verdicts,
            totals.ours_time,
            speed(totals.ours_time),
            totals.theirs_time,
            speed(totals.theirs_time),
            totals.md5_ok,
            totals.md5_bad,
            totals.worst_snr,
        );
    }
    let _ = writeln!(
        text,
        "\nTotal décodage : maison {all_ours:.2?}, Symphonia {all_theirs:.2?}"
    );

    let _ = writeln!(text, "\n## Écarts\n");
    for (path, report) in reports {
        let verdict = report.verdict();
        if verdict == "identique" || verdict == "équivalent" {
            if report.md5 != Some(false) {
                continue;
            }
        }
        let _ = writeln!(text, "{verdict} : {}\n    {report:?}\n    SNR {:.1} dB", path.display(), report.snr_db());
    }

    let _ = writeln!(text, "\n## Détail\n");
    for (path, report) in reports {
        let _ = writeln!(
            text,
            "{} | {} | {} | trames {}/{} | max {:.3e} | SNR {:.1} dB | maison {:.2?} | Symphonia {:.2?} | MD5 {:?}",
            report.verdict(),
            report.group,
            path.display(),
            report.ours_frames,
            report.theirs_frames,
            report.max_difference,
            report.snr_db(),
            report.ours_time,
            report.theirs_time,
            report.md5,
        );
    }
    text
}
