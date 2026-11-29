//! Comparaison temporaire des vrais traitements, ouverture des fichiers comprise.
//! Même corpus et ordre alterné par fichier, après préparation du cache.
//! Travail différent : en-tête maison contre ouverture de conteneur Symphonia.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, IoSliceMut, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::tags::id3_detector::has_id3_tag;
use symphonia::core::codecs::audio::{AudioCodecId, well_known::*};
use symphonia::core::errors::Error;
use symphonia::core::formats::TrackType;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::{MediaSource, MediaSourceStream};

#[cfg(test)]
use crate::analyser::read_audio_format_from;
use crate::analyser::{AudioAnalysis, collect_audio_files_with_progress, read_audio_analysis_from};
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};

const SAMPLES: usize = 6;
type Detection = Result<AudioAnalysis, Error>;

fn symphonia_codec(codec: AudioCodecId) -> AudioCodec {
    match codec {
        CODEC_ID_MP1 => AudioCodec::Mp1,
        CODEC_ID_MP2 => AudioCodec::Mp2,
        CODEC_ID_MP3 => AudioCodec::Mp3,
        CODEC_ID_FLAC => AudioCodec::Flac,
        CODEC_ID_AAC => AudioCodec::Aac,
        CODEC_ID_ALAC => AudioCodec::Alac,
        CODEC_ID_VORBIS => AudioCodec::Vorbis,
        CODEC_ID_OPUS => AudioCodec::Opus,
        CODEC_ID_MONKEYS_AUDIO => AudioCodec::Ape,
        CODEC_ID_DCA => AudioCodec::Dts,
        CODEC_ID_AC3 => AudioCodec::Ac3,
        id if (CODEC_ID_PCM_S32LE..=CODEC_ID_PCM_F64BE_PLANAR).contains(&id) => AudioCodec::Pcm,
        _ => AudioCodec::Unknown,
    }
}

// Les deux moteurs utilisent le même compteur. Il compte les octets retournés
// par Read, y compris les relectures, pas les octets physiques du disque.
struct CountedSource<S> {
    inner: S,
    bytes: Arc<AtomicU64>,
}

impl<S: Read> Read for CountedSource<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.bytes.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }

    fn read_vectored(&mut self, buffers: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        let count = self.inner.read_vectored(buffers)?;
        self.bytes.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

impl<S: Seek> Seek for CountedSource<S> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

impl<S: MediaSource> MediaSource for CountedSource<S> {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }
    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}

fn probe_symphonia(source: Box<dyn MediaSource>) -> Detection {
    let stream = MediaSourceStream::new(source, Default::default());
    // Aucun indice d'extension pour les deux moteurs. Options natives par défaut.
    // Pas de réécriture des marqueurs, de score_format ni de plafond de 16 octets.
    let reader = symphonia::default::get_probe().probe(
        &Hint::new(),
        stream,
        Default::default(),
        Default::default(),
    )?;
    let format = match reader.format_info().short_name {
        "flac" => AudioFileFormat::Flac,
        "ogg" => AudioFileFormat::Ogg,
        "wave" => AudioFileFormat::Wave,
        "aiff" => AudioFileFormat::Aiff,
        "isomp4" => AudioFileFormat::Mpeg4,
        "mp1" | "mp2" | "mp3" => AudioFileFormat::MpegAudio,
        name => return Err(Error::Unsupported(name)),
    };
    // Lire les paramètres de la piste audio native, sans déduire le codec de l'extension.
    let codec = reader
        .default_track(TrackType::Audio)
        .and_then(|track| track.codec_params.as_ref())
        .and_then(|params| params.audio())
        .map(|params| symphonia_codec(params.codec))
        .unwrap_or(AudioCodec::Unknown);
    // Le lecteur est détruit ici : son ouverture et sa fermeture sont mesurées.
    // Aucun décodeur audio n'est créé et aucun next_packet n'est appelé.
    Ok(AudioAnalysis {
        format: AudioFormatResult::Detected(format),
        codec,
    })
}

#[derive(Clone, Copy)]
enum Engine {
    Home,
    Symphonia,
}

struct Pass {
    elapsed: Duration,
    bytes: u64,
    results: Vec<Detection>,
}

impl Pass {
    fn new() -> Self {
        Self {
            elapsed: Duration::ZERO,
            bytes: 0,
            results: Vec::new(),
        }
    }

    fn analyse(&mut self, path: &Path, engine: Engine) {
        let bytes = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let result = File::open(path).map_err(Error::IoError).and_then(|file| {
            let source = CountedSource {
                inner: file,
                bytes: Arc::clone(&bytes),
            };
            match engine {
                Engine::Home => read_audio_analysis_from(source).map_err(Error::IoError),
                Engine::Symphonia => probe_symphonia(Box::new(source)),
            }
        });
        self.elapsed += start.elapsed();
        self.bytes += bytes.load(Ordering::Relaxed);
        // Le stockage et l'affichage des résultats sont hors chronomètre.
        self.results.push(result);
    }
}

pub(in crate::analyser) fn inspect_with_symphonia(path: &Path) {
    let mut pass = Pass::new();
    pass.analyse(path, Engine::Symphonia);
    println!(
        "Symphonia, ouverture native du conteneur : {:?}",
        pass.results[0]
    );
    println!(
        "Octets lus par Symphonia pour ce diagnostic : {}",
        pass.bytes
    );
}

fn print_progress(label: &str, done: usize, total: usize, start: Instant) {
    let percent = if total == 0 {
        100.0
    } else {
        done as f64 * 100.0 / total as f64
    };
    println!(
        "[{label}] {done}/{total} fichiers ({percent:.1} %) | {:.1} s écoulées",
        start.elapsed().as_secs_f64()
    );
}

fn measure_pair(paths: &[PathBuf], round: usize, label: &str) -> (Pass, Pass) {
    let mut home = Pass::new();
    let mut symphonia = Pass::new();
    let start = Instant::now();
    let mut last_update = start;
    print_progress(label, 0, paths.len(), start);
    for (index, path) in paths.iter().enumerate() {
        // Chaque fichier est ouvert deux fois, par les vrais moteurs. Alterner
        // l'ordre par fichier ET par passage limite l'avantage du second accès.
        if (index + round) % 2 == 0 {
            home.analyse(path, Engine::Home);
            symphonia.analyse(path, Engine::Symphonia);
        } else {
            symphonia.analyse(path, Engine::Symphonia);
            home.analyse(path, Engine::Home);
        }
        // Une ligne par seconde environ, entre les fichiers. Les chronomètres
        // des moteurs sont déjà arrêtés : cet affichage n'entre pas dans leur temps.
        if last_update.elapsed() >= Duration::from_secs(1) || index + 1 == paths.len() {
            print_progress(label, index + 1, paths.len(), start);
            last_update = Instant::now();
        }
    }
    (home, symphonia)
}

fn write_summary(output: &mut impl Write, label: &str, passes: &[Pass]) -> io::Result<()> {
    let mut times: Vec<_> = passes.iter().map(|pass| pass.elapsed).collect();
    times.sort();
    let median = (times[SAMPLES / 2 - 1] + times[SAMPLES / 2]) / 2;
    writeln!(output, "\n{label} :")?;
    writeln!(
        output,
        "  Temps total médian : {median:?} (min {:?}, max {:?})",
        times[0],
        times[SAMPLES - 1]
    )?;
    let min_bytes = passes.iter().map(|pass| pass.bytes).min().unwrap();
    let max_bytes = passes.iter().map(|pass| pass.bytes).max().unwrap();
    writeln!(
        output,
        "  Octets lus par passage : {min_bytes} à {max_bytes}"
    )?;

    let mut counts = BTreeMap::new();
    let mut codecs = BTreeMap::new();
    let (mut identified_codecs, mut provisional_codecs, mut unknown_codecs) = (0, 0, 0);
    let (mut detected, mut candidates, mut unknown, mut errors) = (0, 0, 0, 0);
    for result in &passes[0].results {
        match result {
            Ok(analysis) => match &analysis.format {
                AudioFormatResult::Detected(_) => detected += 1,
                AudioFormatResult::Candidate(_) => candidates += 1,
                AudioFormatResult::Unknown => unknown += 1,
                AudioFormatResult::NeedMoreData { .. } => errors += 1,
            },
            Err(Error::Unsupported(_)) => unknown += 1,
            _ => errors += 1,
        }
        if let Ok(analysis) = result {
            if recognized_format(&analysis.format).is_some() {
                let confidence = match &analysis.format {
                    AudioFormatResult::Detected(_) => "Detected",
                    _ => "Candidate",
                };
                if analysis.codec == AudioCodec::Unknown {
                    unknown_codecs += 1;
                } else if confidence == "Detected" {
                    identified_codecs += 1;
                } else {
                    provisional_codecs += 1;
                }
                *codecs
                    .entry(format!("{:?} ({confidence})", analysis.codec))
                    .or_insert(0usize) += 1;
            }
        }
        let label = match result {
            Ok(analysis) => format!("{:?}", analysis.format),
            Err(Error::Unsupported(_)) => "Non reconnu ou non pris en charge".to_string(),
            Err(Error::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                "Fin de fichier pendant l'analyse".to_string()
            }
            Err(Error::IoError(_)) => "Erreur d'accès/lecture".to_string(),
            Err(_) => "Rejet par le lecteur".to_string(),
        };
        *counts.entry(label).or_insert(0usize) += 1;
    }
    writeln!(
        output,
        "  Détectés : {detected}, candidats : {candidates}, non reconnus/non pris en charge : {unknown}, erreurs : {errors}"
    )?;
    writeln!(output, "  Bilan du premier passage mesuré :")?;
    for (result, count) in counts {
        writeln!(output, "    {result} : {count}")?;
    }
    writeln!(output, "  Codecs sur les formats détectés ou candidats :")?;
    writeln!(
        output,
        "    Identifiés sur formats détectés : {identified_codecs}, provisoires sur candidats : {provisional_codecs}, non identifiés : {unknown_codecs}"
    )?;
    for (codec, count) in codecs {
        writeln!(output, "    {codec} : {count}")?;
    }
    Ok(())
}

fn recognized_format(result: &AudioFormatResult) -> Option<&AudioFileFormat> {
    match result {
        AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => Some(format),
        _ => None,
    }
}

fn same_format_result(home: &Detection, symphonia: &Detection) -> bool {
    match (home, symphonia) {
        (Ok(home), Ok(symphonia)) => home.format == symphonia.format,
        // Aucun format dans les deux cas ; le diagnostic reste affiché au bilan.
        (Ok(home), Err(Error::Unsupported(_))) => home.format == AudioFormatResult::Unknown,
        _ => false,
    }
}

// Comparer les codecs seulement lorsque les deux moteurs reconnaissent la même
// famille. Le niveau de confiance du format reste comparé séparément.
fn codec_difference(home: &Detection, symphonia: &Detection) -> bool {
    let (Ok(home), Ok(symphonia)) = (home, symphonia) else {
        return false;
    };
    match (
        recognized_format(&home.format),
        recognized_format(&symphonia.format),
    ) {
        (Some(home_format), Some(symphonia_format)) => {
            home_format == symphonia_format && home.codec != symphonia.codec
        }
        _ => false,
    }
}

fn diagnostic_reason(home: &Detection, symphonia: &Detection) -> Option<&'static str> {
    let Ok(analysis) = home else {
        return Some("Erreur maison");
    };
    match &analysis.format {
        AudioFormatResult::Unknown | AudioFormatResult::NeedMoreData { .. } => match symphonia {
            Ok(analysis) if recognized_format(&analysis.format).is_some() => {
                Some("Non reconnu par maison, reconnu par Symphonia")
            }
            Err(Error::Unsupported(_)) => Some("Non reconnu par les deux"),
            Ok(analysis) if analysis.format == AudioFormatResult::Unknown => {
                Some("Non reconnu par les deux")
            }
            _ => Some("Non reconnu par maison, échec de Symphonia"),
        },
        AudioFormatResult::Candidate(_) => Some("Candidat maison à confirmer"),
        AudioFormatResult::Detected(_) if !same_format_result(home, symphonia) => {
            Some("Désaccord avec Symphonia")
        }
        AudioFormatResult::Detected(_) if codec_difference(home, symphonia) => {
            Some("Codec différent ou non identifié")
        }
        _ => None,
    }
}

struct DiagnosticLog {
    path: PathBuf,
    recorded: usize,
    differences: usize,
    codec_differences: usize,
}

fn write_diagnostic_log(
    log_directory: &Path,
    directory: &Path,
    paths: &[PathBuf],
    home_passes: &[Pass],
    symphonia_passes: &[Pass],
) -> io::Result<DiagnosticLog> {
    fs::create_dir_all(log_directory)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let path = log_directory.join(format!(
        "audio-comparison-{}-{}.log",
        timestamp.as_nanos(),
        std::process::id(),
    ));
    // Nouveau fichier pour chaque exécution, sans écraser un rapport précédent.
    let file = File::options().write(true).create_new(true).open(&path)?;
    let mut log = BufWriter::new(file);
    writeln!(log, "Diagnostic de reconnaissance audio")?;
    writeln!(log, "Dossier : {}", directory.display())?;
    writeln!(log, "Fichiers comparés : {}", paths.len())?;
    writeln!(
        log,
        "Mesures après préparation du cache, ouverture/lectures/analyse/fermeture incluses ; parcours et affichage exclus."
    )?;
    writeln!(
        log,
        "Octets retournés par Read, pas trafic physique. Maison : reconnaissance initiale ; Symphonia : ouverture native du conteneur."
    )?;
    writeln!(
        log,
        "Maison : 16 octets initiaux, saut ID3 éventuel ; confirmation MPEG sur 8 Kio maximum pour un candidat à débit indexé, recherche sur 64 Kio maximum pour un inconnu."
    )?;
    writeln!(
        log,
        "MPEG-4 : parcours des descriptions de piste AAC/ALAC, 64 Kio de métadonnées lus maximum en plus de l'en-tête ; mdat sauté par seek. FLAC natif : codec identifié sans lecture supplémentaire."
    )?;
    writeln!(
        log,
        "WAVE : codec annoncé par fmt (PCM entier, flottant ou extensible), au plus 4096 chunks parcourus sans lire data. MPEG : indice UTF-16LE après échec de la confirmation, jamais exclusion sur FF FE seul."
    )?;
    writeln!(
        log,
        "APE et DTS Core brut : contrôles initiaux dans les 16 octets. AC3 : candidat puis trois en-têtes cohérents dans 8 Kio maximum. Aucun décodage ni contrôle CRC."
    )?;
    writeln!(
        log,
        "DSF : description fmt, 80 octets au total hors ID3. DFF : CMPR dans PROP/SND, au plus 4096 en-têtes de chunks, sans lire les échantillons ; distinction DSD/DST."
    )?;
    writeln!(
        log,
        "AIFF/AIFC : PCM annoncé par COMM, 4096 chunks maximum. Ogg : premier codec Vorbis/Opus/FLAC reconnu dans les pages BOS, budget supplémentaire de 64 Kio, sans validation CRC ni assemblage général des paquets. ID3v2.2/2.3/2.4 : au plus 16 tags initiaux successifs."
    )?;
    writeln!(
        log,
        "Codec Symphonia issu des paramètres de sa piste audio par défaut. Unknown signifie non identifié par notre analyse ou notre adaptation, pas nécessairement absent du fichier."
    )?;
    write_summary(&mut log, "Maison : reconnaissance initiale", home_passes)?;
    write_summary(
        &mut log,
        "Symphonia : ouverture native du conteneur",
        symphonia_passes,
    )?;
    writeln!(log)?;
    writeln!(log, "Résultats du premier passage mesuré.")?;
    writeln!(
        log,
        "Les en-têtes sont relus après les mesures (16 octets maximum)."
    )?;
    writeln!(
        log,
        "Un préfixe ID3 est un indice, pas une preuve du format audio."
    )?;
    writeln!(
        log,
        "Les fichiers non audio peuvent aussi apparaître parmi les inconnus.\n"
    )?;

    let mut recorded = 0;
    let mut differences = 0;
    let mut codec_differences = 0;
    let mut id3_prefixes = 0;
    let mut groups = BTreeMap::new();
    let start = Instant::now();
    let mut last_update = start;
    print_progress("Écriture du rapport", 0, paths.len(), start);
    for (index, (path, (home, symphonia))) in paths
        .iter()
        .zip(
            home_passes[0]
                .results
                .iter()
                .zip(&symphonia_passes[0].results),
        )
        .enumerate()
    {
        let different = !same_format_result(home, symphonia);
        let different_codec = codec_difference(home, symphonia);
        differences += usize::from(different);
        codec_differences += usize::from(different_codec);
        if let Some(reason) = diagnostic_reason(home, symphonia) {
            recorded += 1;
            let extension = path
                .extension()
                .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
                .filter(|extension| !extension.is_empty())
                .unwrap_or_else(|| "(sans extension)".to_string());
            *groups.entry((reason, extension.clone())).or_insert(0usize) += 1;
            writeln!(log, "--- Fichier {recorded} ---")?;
            writeln!(log, "Motif : {reason}")?;
            writeln!(log, "Chemin : {}", path.display())?;
            writeln!(log, "Extension : {extension}")?;
            writeln!(
                log,
                "Maison : {:?}",
                home.as_ref().map(|analysis| &analysis.format)
            )?;
            writeln!(
                log,
                "Symphonia : {:?}",
                symphonia.as_ref().map(|analysis| &analysis.format)
            )?;
            writeln!(
                log,
                "Codec maison : {:?}",
                home.as_ref().map(|analysis| &analysis.codec)
            )?;
            writeln!(
                log,
                "Codec Symphonia : {:?}",
                symphonia.as_ref().map(|analysis| &analysis.codec)
            )?;
            writeln!(log, "Écart : {different}")?;
            writeln!(
                log,
                "Écart codec (même famille reconnue) : {different_codec}"
            )?;

            let mut header = Vec::with_capacity(16);
            match File::open(path).and_then(|file| file.take(16).read_to_end(&mut header)) {
                Ok(_) => {
                    let ascii: String = header
                        .iter()
                        .map(|&byte| {
                            if (0x20..=0x7E).contains(&byte) {
                                byte as char
                            } else {
                                '.'
                            }
                        })
                        .collect();
                    let id3 = has_id3_tag(&header);
                    id3_prefixes += usize::from(id3);
                    writeln!(log, "En-tête hex : {header:02X?}")?;
                    writeln!(log, "En-tête ASCII : {ascii:?}")?;
                    writeln!(log, "Préfixe ID3 observé : {id3}")?;
                }
                // Conserver le diagnostic des moteurs même si le fichier a
                // disparu ou est devenu inaccessible depuis le passage mesuré.
                Err(error) => writeln!(log, "Erreur de relecture de l'en-tête : {error}")?,
            }
            writeln!(log)?;
        }
        if last_update.elapsed() >= Duration::from_secs(1) || index + 1 == paths.len() {
            print_progress("Écriture du rapport", index + 1, paths.len(), start);
            last_update = Instant::now();
        }
    }
    writeln!(log, "=== Bilan ===")?;
    writeln!(log, "Fichiers consignés : {recorded}")?;
    writeln!(
        log,
        "Écarts de format ou de niveau de confiance : {differences}"
    )?;
    writeln!(
        log,
        "Écarts de codec sur une même famille reconnue : {codec_differences}"
    )?;
    writeln!(
        log,
        "En-têtes consignés commençant par ID3 : {id3_prefixes}"
    )?;
    writeln!(log, "Répartition par motif et extension :")?;
    for ((reason, extension), count) in groups {
        writeln!(log, "  {reason} | {extension} : {count}")?;
    }
    log.flush()?;
    Ok(DiagnosticLog {
        path,
        recorded,
        differences,
        codec_differences,
    })
}

pub fn compare_audio_detection(directory: impl AsRef<Path>) -> io::Result<()> {
    let directory = directory.as_ref();
    let mut paths = Vec::new();
    println!("Recensement des fichiers : {}", directory.display());
    let start = Instant::now();
    let mut last_update = start;
    collect_audio_files_with_progress(directory, &mut paths, &mut |count| {
        if last_update.elapsed() >= Duration::from_secs(1) {
            println!(
                "[Recensement] {count} fichiers trouvés | {:.1} s écoulées",
                start.elapsed().as_secs_f64()
            );
            last_update = Instant::now();
        }
    })?;
    let traversal_time = start.elapsed();
    println!("[Recensement terminé] {} fichiers trouvés", paths.len());
    paths.sort();

    println!("Comparaison réelle : {}", directory.display());
    println!(
        "Fichiers comparés : {}, parcours commun : {traversal_time:?}",
        paths.len()
    );
    println!("Même corpus, aucun filtre ni indice d'extension, exécution séquentielle.");
    println!(
        "Maison : 16 octets initiaux, puis saut ID3 et 16 octets supplémentaires si nécessaire."
    );
    println!(
        "Si le format est inconnu : recherche MPEG sur 64 Kio maximum, avec trois en-têtes cohérents."
    );
    println!(
        "Si MPEG est candidat avec débit indexé : confirmation sur 8 Kio maximum, avec trois en-têtes cohérents."
    );
    println!(
        "Codec MPEG-4 : parcours des boxes utiles, avec 64 Kio de lectures supplémentaires maximum, sans charger mdat."
    );
    println!(
        "Codec WAVE : parcours de fmt pour PCM entier/flottant/extensible, sans lire les échantillons."
    );
    println!(
        "APE et DTS Core brut : reconnaissance initiale ; AC3 : confirmation sur 8 Kio maximum."
    );
    println!(
        "Codecs DSF/DFF : description DSD/DST, échantillons sautés ; 80 octets pour DSF, au plus 4096 chunks pour DFF."
    );
    println!(
        "Codecs AIFF/Ogg : PCM dans COMM, Vorbis/Opus/FLAC dans les pages BOS ; parcours bornés. Saut ID3v2.2/2.3/2.4, au plus 16 tags successifs."
    );
    println!(
        "Symphonia 0.6.1 : vrai Probe::probe, ouverture du conteneur et métadonnées éventuelles."
    );
    println!("Travail différent : ce test ne mesure pas deux détecteurs internes équivalents.");
    println!(
        "ASF, DSF, DFF, APE, DTS brut et AC3 ne sont pas pris en charge par les lecteurs Symphonia activés dans ce test."
    );
    if paths.is_empty() {
        return Ok(());
    }

    // Initialiser le registre paresseux avant les mesures et préparer les deux
    // chemins d'accès. Aucun vidage forcé du cache système ou réseau.
    let _ = symphonia::default::get_probe();
    println!("Préparation du cache, puis {SAMPLES} passages mesurés avec les deux moteurs.");
    let _ = measure_pair(&paths, 0, "Préparation du cache");
    let mut home_passes = Vec::new();
    let mut symphonia_passes = Vec::new();
    for sample in 0..SAMPLES {
        let label = format!("Passage mesuré {}/{SAMPLES}", sample + 1);
        let (home, symphonia) = measure_pair(&paths, sample + 1, &label);
        home_passes.push(home);
        symphonia_passes.push(symphonia);
    }
    println!("Ouverture, lectures, analyse et fermeture incluses ; parcours et affichage exclus.");
    println!("Mesures instrumentées, après préparation du cache ; pas une mesure à froid.");
    println!("Les octets comptés sont ceux retournés par Read, pas le trafic physique du disque.");
    write_summary(
        &mut io::stdout().lock(),
        "Maison : reconnaissance initiale",
        &home_passes,
    )?;
    write_summary(
        &mut io::stdout().lock(),
        "Symphonia : ouverture native du conteneur",
        &symphonia_passes,
    )?;

    // Le rapport est créé à la racine du projet, hors de la bibliothèque audio.
    let backend_directory = Path::new(env!("CARGO_MANIFEST_DIR"));
    let log_directory = backend_directory.join("logs");
    let report = write_diagnostic_log(
        &log_directory,
        directory,
        &paths,
        &home_passes,
        &symphonia_passes,
    )?;
    println!(
        "Écarts de format ou de niveau de confiance au premier passage : {}",
        report.differences
    );
    println!(
        "Écarts de codec sur une même famille reconnue : {}",
        report.codec_differences
    );
    println!("Fichiers consignés pour analyse : {}", report.recorded);
    println!("Rapport diagnostic : {}", report.path.display());
    println!("Un accord sur la famille ne signifie pas une validation identique du fichier.");
    println!(
        "Candidate(MpegAudio) et Detected(MpegAudio) comptent encore comme un écart de résultat, même si la famille est identique."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn wave() -> Vec<u8> {
        // PCM mono, 8 kHz, 16 bits, un échantillon silencieux.
        b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0".to_vec()
    }

    #[test]
    fn invokes_native_probe_and_counts_its_actual_reads() {
        let bytes = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            inner: Cursor::new(wave()),
            bytes: Arc::clone(&bytes),
        };
        assert_eq!(
            probe_symphonia(Box::new(source)).unwrap(),
            AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::Wave),
                codec: AudioCodec::Pcm,
            }
        );
        assert!(bytes.load(Ordering::Relaxed) > 16);
    }

    #[test]
    fn both_engines_identify_layer_iii_on_a_constructed_header_sequence() {
        // Suite reconstituée pour comparer la reconnaissance, sans décoder le contenu.
        let mut file = vec![0; 5 * 417];
        for position in [0, 417, 834, 1251, 1668] {
            file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        }
        let home = read_audio_analysis_from(Cursor::new(&file)).unwrap();
        let native = probe_symphonia(Box::new(Cursor::new(file))).unwrap();
        assert_eq!(
            home,
            AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
                codec: AudioCodec::Mp3,
            }
        );
        assert_eq!(home, native);
    }

    #[test]
    fn home_reader_keeps_its_production_limit() {
        let bytes = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            inner: Cursor::new(wave()),
            bytes: Arc::clone(&bytes),
        };
        assert_eq!(
            read_audio_format_from(source).unwrap(),
            AudioFormatResult::Detected(AudioFileFormat::Wave)
        );
        // En-tête initial 16 + en-tête fmt 8 + contenu fmt 16, sans lire data.
        assert_eq!(bytes.load(Ordering::Relaxed), 40);
    }

    #[test]
    fn home_reader_seeks_over_a_large_id3_without_reading_its_payload() {
        let mut file = b"ID3\x03\0\0\x01\x05\x45\x11".to_vec();
        file.resize(2_187_931, 0);
        file.extend_from_slice(&[
            0xFF, 0xFB, 0xE0, 0x64, 0, 15, 240, 0, 0, 105, 0, 0, 0, 8, 0, 0,
        ]);
        let bytes = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            inner: Cursor::new(file),
            bytes: Arc::clone(&bytes),
        };
        assert_eq!(
            read_audio_format_from(source).unwrap(),
            AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
        );
        assert_eq!(bytes.load(Ordering::Relaxed), 32);
    }

    #[test]
    fn home_resynchronization_counts_only_the_bounded_window_after_id3() {
        let mut file = b"ID3\x03\0\0\x01\x05\x45\x11".to_vec();
        let after_tag = 2_187_931;
        file.resize(after_tag + 100_000, 0);
        for position in [after_tag + 1034, after_tag + 2078, after_tag + 3122] {
            file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
        }
        let bytes = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            inner: Cursor::new(file),
            bytes: Arc::clone(&bytes),
        };
        assert_eq!(
            read_audio_format_from(source).unwrap(),
            AudioFormatResult::Detected(AudioFileFormat::MpegAudio)
        );
        assert_eq!(bytes.load(Ordering::Relaxed), 16 + 65_536);
    }

    #[test]
    fn home_confirmation_skips_large_id3_and_reads_only_8_kib_of_audio() {
        let mut file = b"ID3\x03\0\0\x01\x05\x45\x11".to_vec();
        let after_tag = 2_187_931;
        file.resize(after_tag + 100_000, 0);
        for position in [after_tag, after_tag + 1044, after_tag + 2088] {
            file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
        }
        let bytes = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            inner: Cursor::new(file),
            bytes: Arc::clone(&bytes),
        };
        assert_eq!(
            read_audio_analysis_from(source).unwrap(),
            AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
                codec: AudioCodec::Mp3,
            }
        );
        assert_eq!(bytes.load(Ordering::Relaxed), 16 + 8192);
    }

    #[test]
    fn separates_format_confidence_from_codec_differences() {
        let home = Ok(AudioAnalysis {
            format: AudioFormatResult::Candidate(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp3,
        });
        let native = Ok(AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp3,
        });
        assert!(!same_format_result(&home, &native));
        assert!(!codec_difference(&home, &native));

        let home = Ok(AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::Wave),
            codec: AudioCodec::Unknown,
        });
        let native = Ok(AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::Wave),
            codec: AudioCodec::Pcm,
        });
        assert!(same_format_result(&home, &native));
        assert!(codec_difference(&home, &native));
        assert_eq!(
            diagnostic_reason(&home, &native),
            Some("Codec différent ou non identifié")
        );

        let other_format = Ok(AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp3,
        });
        assert!(!codec_difference(&home, &other_format));
    }

    #[test]
    fn summary_keeps_provisional_and_confirmed_codecs_separate() {
        let passes: Vec<_> = (0..SAMPLES)
            .map(|_| Pass {
                elapsed: Duration::from_millis(1),
                bytes: 100,
                results: vec![
                    Ok(AudioAnalysis {
                        format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
                        codec: AudioCodec::Mp3,
                    }),
                    Ok(AudioAnalysis {
                        format: AudioFormatResult::Candidate(AudioFileFormat::MpegAudio),
                        codec: AudioCodec::Mp3,
                    }),
                    Ok(AudioAnalysis {
                        format: AudioFormatResult::Detected(AudioFileFormat::Flac),
                        codec: AudioCodec::Unknown,
                    }),
                    Err(Error::Unsupported("unknown")),
                ],
            })
            .collect();
        let mut output = Vec::new();
        write_summary(&mut output, "Test", &passes).unwrap();
        let summary = String::from_utf8(output).unwrap();
        assert!(summary.contains(
            "Détectés : 2, candidats : 1, non reconnus/non pris en charge : 1, erreurs : 0"
        ));
        assert!(summary.contains(
            "Identifiés sur formats détectés : 1, provisoires sur candidats : 1, non identifiés : 1"
        ));
        assert!(summary.contains("Mp3 (Detected) : 1"));
        assert!(summary.contains("Mp3 (Candidate) : 1"));
        assert!(summary.contains("Unknown (Detected) : 1"));
    }

    #[test]
    fn report_records_a_missing_codec_even_when_formats_agree() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rustmusic-audio-report-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.aiff");
        // AIFF PCM mono, 8 kHz, 16 bits. Le codec manquant sera simulé :
        // ce test vérifie le rapport, indépendamment de la couverture du lecteur.
        let fixture = b"FORM\0\0\0\x30AIFFCOMM\0\0\0\x12\0\x01\0\0\0\x01\0\x10\x40\x0B\xFA\0\0\0\0\0\0\0SSND\0\0\0\x0A\0\0\0\0\0\0\0\0\0\0";
        fs::write(&path, fixture).unwrap();
        let paths = [path.clone()];
        let mut home_passes = Vec::new();
        let mut native_passes = Vec::new();
        for _ in 0..SAMPLES {
            let mut home = Pass::new();
            home.analyse(&path, Engine::Home);
            home.results[0].as_mut().unwrap().codec = AudioCodec::Unknown;
            let mut native = Pass::new();
            native.analyse(&path, Engine::Symphonia);
            home_passes.push(home);
            native_passes.push(native);
        }
        let report =
            write_diagnostic_log(&directory, &directory, &paths, &home_passes, &native_passes)
                .unwrap();
        let contents = fs::read_to_string(&report.path).unwrap();
        // Supprimer uniquement les fichiers temporaires créés par ce test.
        fs::remove_file(&report.path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&directory).unwrap();
        assert_eq!(report.differences, 0);
        assert_eq!(report.codec_differences, 1);
        assert_eq!(report.recorded, 1);
        assert!(contents.contains("Maison : Ok(Detected(Aiff))"));
        assert!(contents.contains("Symphonia : Ok(Detected(Aiff))"));
        assert!(contents.contains("Codec maison : Ok(Unknown)"));
        assert!(contents.contains("Codec Symphonia : Ok(Pcm)"));
        assert!(contents.contains("Écart : false"));
        assert!(contents.contains("Écart codec (même famille reconnue) : true"));
    }

    #[test]
    fn does_not_hide_native_rejection_of_a_truncated_container() {
        let header = wave()[..16].to_vec();
        assert_eq!(
            crate::source::format::detect_audio_format(&header),
            AudioFormatResult::Detected(AudioFileFormat::Wave)
        );
        assert_eq!(
            read_audio_format_from(Cursor::new(&header))
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(probe_symphonia(Box::new(Cursor::new(header))).is_err());
    }
}
