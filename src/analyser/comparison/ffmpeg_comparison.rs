//! Comparaison temporaire du décodage maison avec FFmpeg, pour les formats que Symphonia ne
//! décode pas (Opus, APE, AC-3, DTS, DST, WMA…). FFmpeg reste un outil externe de référence :
//! il est lancé comme processus (`RUSTMUSIC_FFMPEG` ou `--ffmpeg`), jamais lié au projet.
//!
//! Justesse : notre décodeur et la sortie PCM de FFmpeg (tube `-f s32le` ou `-f f32le`) sont
//! comparés bloc par bloc. Sans perte : égalité exacte sur des entiers alignés à gauche sur
//! 32 bits. Avec perte : SNR, « équivalent » au-delà de 90 dB.
//! Vitesse : temps processeur de notre décodage seul (fichier en mémoire, thread courant), face
//! au temps processeur rapporté par `ffmpeg -benchmark -threads 1 … -f null -` (lecture,
//! démultiplexage et décodage). Les deux mesures ignorent ainsi la charge de la machine.
//! DSD (DST, DSF, DFF) : FFmpeg ne rend pas le DSD brut ; voir `dsd_ffmpeg_comparison`.

use super::dsd_ffmpeg_comparison::compare_dsd_with_ffmpeg;
use crate::analyser::analyse_audio_file;
use crate::source::codec::AudioCodec;
use crate::source::format::AudioFormatResult;
use crate::decoder::{AudioDecoder, AudioPlanes, DecoderOptions, SampleFormat, open_audio_decoder_from};
use crate::util::collect_audio::collect_audio_files_with_progress;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct FfmpegComparisonOptions {
    pub ffmpeg: Option<PathBuf>,
    pub per_group: Option<usize>,
    pub codecs: Vec<String>,
    /// AC-3 / E-AC-3 : reproduire le défaut de recouvrement de FFmpeg (voir `decoder::ac3`).
    pub ac3_ffmpeg_compat: bool,
    /// Options de décodage passées à FFmpeg avant `-i` (ex. `-core_only 1` pour le DTS Core).
    pub input_args: Vec<String>,
}

#[derive(Debug, Default)]
struct Report {
    group: String,
    lossless: bool,
    ours_frames: u64,
    theirs_frames: u64,
    different: u64,
    first_difference: Option<u64>,
    max_difference: f64,
    signal: f64,
    error: f64,
    ours_time: Duration,
    theirs_time: Option<Duration>,
    ours_error: Option<String>,
    theirs_error: Option<String>,
    sample_rate: u32,
    /// Référence FFmpeg en entiers 16 bits : l'écart toléré se mesure en LSB, pas en SNR.
    sixteen_bit_reference: bool,
}

impl Report {
    fn snr(&self) -> f64 {
        if self.error == 0.0 { f64::INFINITY } else { 10.0 * (self.signal / self.error).log10() }
    }

    fn verdict(&self) -> &'static str {
        match (&self.ours_error, &self.theirs_error) {
            (Some(_), Some(_)) => "erreur des deux moteurs",
            (Some(_), None) => "erreur maison",
            (None, Some(_)) => "erreur FFmpeg",
            _ if self.ours_frames != self.theirs_frames => "durées différentes",
            _ if self.different == 0 => "identique",
            _ if !self.lossless && self.snr() >= 90.0 => "équivalent",
            // Notre flottant face au 16 bits de FFmpeg : au plus deux pas de quantification.
            _ if self.sixteen_bit_reference && self.max_difference <= 2.0 / 32_768.0 => "équivalent",
            _ => "différent",
        }
    }
}

/// Options de notre décodage pour la comparaison : FFmpeg ne retire ni le retard de synthèse
/// ni le silence d'encodeur de Musepack (libmpcdec, la référence, retire les deux).
fn comparison_options(codec: AudioCodec) -> DecoderOptions {
    match codec {
        AudioCodec::Musepack => DecoderOptions { gapless: false },
        // FFmpeg garde le retard de l'encodeur Speex en tête (dates négatives).
        AudioCodec::Speex => DecoderOptions { gapless: false },
        _ => DecoderOptions::default(),
    }
}

fn is_lossless(codec: AudioCodec) -> bool {
    matches!(codec, AudioCodec::Flac | AudioCodec::Alac | AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw | AudioCodec::Ape | AudioCodec::WavPack | AudioCodec::Tta | AudioCodec::TrueHd | AudioCodec::Mlp | AudioCodec::Dst)
}

/// Options de décodage FFmpeg alignées sur nos choix : AC-3 / E-AC-3 sans compression
/// dynamique (dynrng ignoré par défaut, voir `decoder::ac3`) ; MP1 / MP2 par les décodeurs
/// flottants (ceux choisis par défaut travaillent en virgule fixe, moins précis).
fn ffmpeg_decoder_args(codec: AudioCodec) -> &'static [&'static str] {
    match codec {
        AudioCodec::Ac3 | AudioCodec::Eac3 => &["-drc_scale", "0"],
        AudioCodec::Mp1 => &["-c:a", "mp1float"],
        AudioCodec::Mp2 => &["-c:a", "mp2float"],
        // Référence : libspeex (le décodeur natif de FFmpeg en est un portage approché).
        AudioCodec::Speex => &["-c:a", "libspeex"],
        // Référence : opencore-amr (le décodeur natif de FFmpeg en est une réécriture).
        AudioCodec::AmrNb => &["-c:a", "libopencore_amrnb"],
        AudioCodec::AmrWb => &["-c:a", "libopencore_amrwb"],
        _ => &[],
    }
}

fn ffmpeg_path(options: &FfmpegComparisonOptions) -> PathBuf {
    options
        .ffmpeg
        .clone()
        .or_else(|| std::env::var_os("RUSTMUSIC_FFMPEG").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

/// Temps processeur (utilisateur + noyau) du thread courant ; `None` si indisponible.
#[cfg(windows)]
fn thread_cpu_time() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let empty = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut times = [empty; 4];
    let [creation, exit, kernel, user] = &mut times;
    // SAFETY : quatre FILETIME valides en écriture ; GetCurrentThread rend un pseudo-handle
    // toujours valide pour le thread appelant, sans fermeture nécessaire.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), creation, exit, kernel, user) };
    if ok == 0 {
        return None;
    }
    let ticks = |time: &FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    // Unités de 100 ns.
    Some(Duration::from_nanos((ticks(&times[2]) + ticks(&times[3])) * 100))
}

#[cfg(not(windows))]
fn thread_cpu_time() -> Option<Duration> {
    None
}

/// Temps processeur de FFmpeg sur un seul thread (`bench: utime=…s`).
fn ffmpeg_cpu_time(ffmpeg: &Path, path: &Path, codec: AudioCodec, input_args: &[String]) -> Option<Duration> {
    let output = Command::new(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-benchmark", "-threads", "1"])
        .args(ffmpeg_decoder_args(codec))
        .args(input_args)
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stderr);
    let start = text.find("utime=")? + 6;
    let end = start + text[start..].find('s')?;
    text[start..end].parse::<f64>().ok().map(Duration::from_secs_f64)
}

fn compare_file(ffmpeg: &Path, path: &Path, group: String, codec: AudioCodec, input_args: &[String]) -> Report {
    let lossless = is_lossless(codec);
    // FFmpeg décode Musepack en virgule fixe, sur 16 bits.
    let sixteen_bit_reference = codec == AudioCodec::Musepack;
    let mut report = Report { group, lossless, sixteen_bit_reference, ..Report::default() };
    let data: Arc<[u8]> = match fs::read(path) {
        Ok(data) => data.into(),
        Err(error) => {
            report.ours_error = Some(format!("lecture : {error}"));
            report.theirs_error = Some("non lancé".into());
            return report;
        }
    };

    // Passe chronométrée : notre décodage seul, sur la copie en mémoire.
    let timed = open_audio_decoder_from(Box::new(Cursor::new(data.clone())), comparison_options(codec));
    match timed {
        Ok(mut decoder) => {
            let started = Instant::now();
            let cpu_started = thread_cpu_time();
            loop {
                match decoder.next_block() {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(error) => {
                        report.ours_error = Some(format!("décodage : {error}"));
                        break;
                    }
                }
            }
            // Temps processeur quand il est disponible, sinon temps mural.
            report.ours_time = match (cpu_started, thread_cpu_time()) {
                (Some(start), Some(end)) => end.saturating_sub(start),
                _ => started.elapsed(),
            };
        }
        Err(error) => report.ours_error = Some(format!("ouverture : {error}")),
    }
    report.theirs_time = ffmpeg_cpu_time(ffmpeg, path, codec, input_args);

    // Passe de comparaison.
    let mut ours: Option<Box<dyn AudioDecoder>> = if report.ours_error.is_none() {
        open_audio_decoder_from(Box::new(Cursor::new(data)), comparison_options(codec)).ok()
    } else {
        None
    };
    let spec = ours.as_ref().map(|decoder| decoder.spec());
    let channels = spec.map_or(2, |spec| usize::from(spec.channels));
    report.sample_rate = spec.map_or(0, |spec| spec.sample_rate);
    if let (Some(decoder), Some(spec)) = (ours.as_mut(), spec.filter(|spec| spec.format == SampleFormat::Dsd)) {
        // DSD : comparaison bit à bit au travers de la conversion PCM de FFmpeg (Fs/8).
        let result = compare_dsd_with_ffmpeg(ffmpeg, path, decoder.as_mut());
        report.sample_rate = spec.sample_rate / 8;
        report.ours_frames = result.ours_frames;
        report.theirs_frames = result.theirs_frames;
        report.different = result.different;
        report.first_difference = result.first_difference;
        report.max_difference = result.max_difference;
        report.signal = result.signal;
        report.error = result.error;
        report.ours_error = result.ours_error;
        report.theirs_error = result.theirs_error;
        return report;
    }
    // DTS : sans perte quand notre sortie est entière (XLL, DTS-HD Master Audio).
    if codec == AudioCodec::Dts && matches!(spec.map(|spec| spec.format), Some(SampleFormat::Int { .. })) {
        report.lossless = true;
    }
    let integer = report.lossless && matches!(spec.map(|spec| spec.format), Some(SampleFormat::Int { .. }));
    let mut child = match Command::new(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-v", "error"])
        .args(ffmpeg_decoder_args(codec))
        .args(input_args)
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-f", if integer { "s32le" } else { "f32le" }, "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            report.theirs_error = Some(format!("lancement : {error}"));
            return report;
        }
    };
    let mut stdout = child.stdout.take().unwrap();
    let mut theirs_bytes: Vec<u8> = Vec::new();
    let mut ours_values: Vec<f64> = Vec::new();
    let mut chunk = vec![0u8; 1 << 16];
    let mut theirs_done = false;
    let mut compared = 0u64;
    let scale = if integer { 1.0 / 2_147_483_648.0 } else { 1.0 };
    loop {
        // Avancer le côté en retard.
        let theirs_samples = theirs_bytes.len() / 4;
        if !theirs_done && (theirs_samples <= ours_values.len() || ours.is_none()) {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => theirs_done = true,
                Ok(count) => theirs_bytes.extend_from_slice(&chunk[..count]),
            }
        } else if let Some(decoder) = ours.as_mut() {
            match decoder.next_block() {
                Ok(Some(block)) => {
                    report.ours_frames += block.frames as u64;
                    match block.planes {
                        AudioPlanes::Int(planes) => {
                            let SampleFormat::Int { bits } = block.spec.format else { break };
                            let shift = 32 - u32::from(bits);
                            for frame in 0..block.frames {
                                for plane in &planes[..channels] {
                                    let value = plane[frame].wrapping_shl(shift);
                                    ours_values.push(if integer {
                                        f64::from(value)
                                    } else {
                                        f64::from(value) / 2_147_483_648.0
                                    });
                                }
                            }
                        }
                        AudioPlanes::Float(planes) => {
                            // Face au 16 bits de FFmpeg, nos dépassements de ±1 sont écrêtés
                            // comme les siens.
                            let (low, high) = if report.sixteen_bit_reference { (-1.0, 32_767.0 / 32_768.0) } else { (f64::MIN, f64::MAX) };
                            for frame in 0..block.frames {
                                for plane in &planes[..channels] {
                                    ours_values.push(f64::from(plane[frame]).clamp(low, high));
                                }
                            }
                        }
                        AudioPlanes::Dsd(_) => {
                            report.ours_error = Some("sortie DSD non comparable".into());
                            ours = None;
                        }
                    }
                }
                Ok(None) => ours = None,
                Err(error) => {
                    report.ours_error = Some(format!("décodage : {error}"));
                    ours = None;
                }
            }
        } else if theirs_done {
            break;
        }
        // Comparer la partie commune.
        let available = (theirs_bytes.len() / 4).min(ours_values.len());
        for index in 0..available {
            let raw: [u8; 4] = theirs_bytes[index * 4..index * 4 + 4].try_into().unwrap();
            let reference = if integer {
                f64::from(i32::from_le_bytes(raw))
            } else {
                f64::from(f32::from_le_bytes(raw))
            };
            let value = ours_values[index];
            let signal = reference * scale;
            report.signal += signal * signal;
            if value != reference {
                let difference = (value - reference) * scale;
                report.error += difference * difference;
                report.max_difference = report.max_difference.max(difference.abs());
                report.different += 1;
                report.first_difference.get_or_insert((compared + index as u64) / channels as u64);
            }
        }
        compared += available as u64;
        theirs_bytes.drain(..available * 4);
        ours_values.drain(..available);
        if theirs_done && ours.is_none() {
            break;
        }
    }
    report.theirs_frames = (compared + (theirs_bytes.len() / 4) as u64) / channels as u64;
    let status = child.wait();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    if status.map(|status| !status.success()).unwrap_or(true) || (report.theirs_frames == 0 && !stderr.trim().is_empty()) {
        report.theirs_error = Some(stderr.lines().take(3).collect::<Vec<_>>().join(" | "));
    }
    report
}

pub fn compare_with_ffmpeg(directory: impl AsRef<Path>, options: &FfmpegComparisonOptions) -> io::Result<()> {
    let ffmpeg = ffmpeg_path(options);
    let directory = directory.as_ref();
    crate::decoder::ac3::set_ffmpeg_compatibility(options.ac3_ffmpeg_compat);
    let mut paths = Vec::new();
    collect_audio_files_with_progress(directory, &mut paths, &mut |_| {})?;
    paths.sort();
    let mut groups: BTreeMap<String, Vec<(PathBuf, AudioCodec)>> = BTreeMap::new();
    for path in paths {
        let Ok(analysis) = analyse_audio_file(&path) else { continue };
        let format = match analysis.format {
            AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
            _ => continue,
        };
        let codec_name = format!("{:?}", analysis.codec).to_ascii_lowercase();
        if !options.codecs.is_empty() && !options.codecs.iter().any(|codec| codec.eq_ignore_ascii_case(&codec_name)) {
            continue;
        }
        groups.entry(format!("{format:?}/{:?}", analysis.codec)).or_default().push((path, analysis.codec));
    }
    let mut selected = Vec::new();
    for (group, entries) in groups {
        let total = entries.len();
        let limit = options.per_group.unwrap_or(total).min(total);
        for index in 0..limit {
            let (path, codec) = entries[index * total / limit].clone();
            selected.push((path, group.clone(), codec));
        }
    }
    eprintln!("Fichiers comparés à FFmpeg : {}", selected.len());

    let mut reports = Vec::new();
    for (index, (path, group, codec)) in selected.iter().enumerate() {
        eprint!("\r[{}/{}] {group:<40}", index + 1, selected.len());
        reports.push((path.clone(), compare_file(&ffmpeg, path, group.clone(), *codec, &options.input_args)));
    }
    eprintln!();

    let mut text = String::new();
    let _ = writeln!(text, "# Comparaison du décodage maison / FFmpeg\n\nDossier : {}\n", directory.display());
    let mut totals: BTreeMap<&str, (usize, BTreeMap<&str, usize>, Duration, Duration, f64, f64)> = BTreeMap::new();
    for (_, report) in &reports {
        let entry = totals.entry(&report.group).or_insert((0, BTreeMap::new(), Duration::ZERO, Duration::ZERO, 0.0, f64::INFINITY));
        entry.0 += 1;
        *entry.1.entry(report.verdict()).or_default() += 1;
        if report.ours_error.is_none() && report.theirs_error.is_none() {
            entry.2 += report.ours_time;
            entry.3 += report.theirs_time.unwrap_or_default();
            if report.sample_rate > 0 {
                entry.4 += report.ours_frames as f64 / f64::from(report.sample_rate);
            }
            entry.5 = entry.5.min(report.snr());
        }
    }
    let _ = writeln!(text, "## Bilan par format/codec\n");
    for (group, (count, verdicts, ours, theirs, seconds, snr)) in &totals {
        let ratio = if ours.is_zero() { 0.0 } else { theirs.as_secs_f64() / ours.as_secs_f64() };
        let realtime = if ours.is_zero() { 0.0 } else { seconds / ours.as_secs_f64() };
        let _ = writeln!(
            text,
            "{group} : {count} fichiers, {verdicts:?}\n    maison (temps processeur) {ours:.2?} ({realtime:.0}× temps réel), FFmpeg (temps processeur, 1 thread) {theirs:.2?}, maison {ratio:.2}× plus rapide, pire SNR {snr:.1} dB"
        );
    }
    let _ = writeln!(text, "\n## Écarts\n");
    for (path, report) in &reports {
        if !matches!(report.verdict(), "identique" | "équivalent") {
            let _ = writeln!(text, "{} : {}\n    {report:?}\n    SNR {:.1} dB", report.verdict(), path.display(), report.snr());
        }
    }
    let _ = writeln!(text, "\n## Détail\n");
    for (path, report) in &reports {
        let _ = writeln!(
            text,
            "{} | {} | {} | trames {}/{} | max {:.3e} | SNR {:.1} dB | maison {:.2?} | FFmpeg {:?}",
            report.verdict(), report.group, path.display(), report.ours_frames, report.theirs_frames,
            report.max_difference, report.snr(), report.ours_time, report.theirs_time,
        );
    }
    print!("{}", text.split("\n## Écarts").next().unwrap_or(&text));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("logs");
    fs::create_dir_all(&root)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let log = root.join(format!("audio-ffmpeg-{stamp}-{}.log", std::process::id()));
    fs::write(&log, text)?;
    println!("Rapport : {}", log.display());
    Ok(())
}
