//! Comparaisons AVANT/APRÈS v1 (CPU) et v2 (regroupement des lectures).
//! Ouverture, analyse et fermeture incluses ; regroupements et affichage exclus.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, IoSliceMut, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{optimization_baseline, optimization_io_baseline};
use crate::analyser::{
    AudioAnalysis, collect_audio_files_with_progress, read_audio_analysis_from,
};

const SAMPLES: usize = 6;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Cpu,
    Io,
}

impl Stage {
    fn label(self) -> &'static str {
        match self {
            Self::Cpu => "v1 CPU MPEG/AC-3",
            Self::Io => "v2 regroupement des lectures",
        }
    }

    fn valid_accesses(self, before: Accesses, after: Accesses) -> bool {
        match self {
            Self::Cpu => before == after,
            // Seul le nombre d'appels de lecture est volontairement modifié.
            Self::Io => {
                before.bytes == after.bytes
                    && before.seeks == after.seeks
                    && before.positions == after.positions
            }
        }
    }
}

fn read_variant(stage: Stage, before: bool, source: impl Read + Seek) -> io::Result<AudioAnalysis> {
    match (stage, before) {
        (Stage::Cpu, true) => optimization_baseline::read_audio_analysis_from(source),
        (Stage::Cpu, false) | (Stage::Io, true) => {
            optimization_io_baseline::read_audio_analysis_from(source)
        }
        (Stage::Io, false) => read_audio_analysis_from(source),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Phases {
    open: Duration,
    read: Duration,
    seek: Duration,
    position: Duration,
    analysis: Duration,
    close: Duration,
}

impl Phases {
    fn add(&mut self, other: Self) {
        self.open += other.open;
        self.read += other.read;
        self.seek += other.seek;
        self.position += other.position;
        self.analysis += other.analysis;
        self.close += other.close;
    }

    fn accounted(self) -> Duration {
        self.open + self.read + self.seek + self.position + self.analysis + self.close
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Accesses {
    pub(super) bytes: u64,
    pub(super) reads: u64,
    pub(super) seeks: u64,
    pub(super) positions: u64,
}

impl Accesses {
    pub(super) fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.reads += other.reads;
        self.seeks += other.seeks;
        self.positions += other.positions;
    }
}

struct CountedSource<'a, S> {
    inner: S,
    accesses: &'a mut Accesses,
    phases: Option<&'a mut Phases>,
}

impl<S: Read> Read for CountedSource<'_, S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.accesses.reads += 1;
        let start = self.phases.as_ref().map(|_| Instant::now());
        let result = self.inner.read(buffer);
        if let (Some(phases), Some(start)) = (&mut self.phases, start) {
            phases.read += start.elapsed();
        }
        let count = result?;
        self.accesses.bytes += count as u64;
        Ok(count)
    }

    fn read_vectored(&mut self, buffers: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        self.accesses.reads += 1;
        let start = self.phases.as_ref().map(|_| Instant::now());
        let result = self.inner.read_vectored(buffers);
        if let (Some(phases), Some(start)) = (&mut self.phases, start) {
            phases.read += start.elapsed();
        }
        let count = result?;
        self.accesses.bytes += count as u64;
        Ok(count)
    }
}

impl<S: Seek> Seek for CountedSource<'_, S> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.accesses.seeks += 1;
        let start = self.phases.as_ref().map(|_| Instant::now());
        let result = self.inner.seek(position);
        if let (Some(phases), Some(start)) = (&mut self.phases, start) {
            phases.seek += start.elapsed();
        }
        result
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        self.accesses.positions += 1;
        let start = self.phases.as_ref().map(|_| Instant::now());
        let result = self.inner.stream_position();
        if let (Some(phases), Some(start)) = (&mut self.phases, start) {
            phases.position += start.elapsed();
        }
        result
    }
}

pub(super) struct Measurement {
    pub(super) elapsed: Duration,
    pub(super) accesses: Accesses,
    pub(super) result: io::Result<AudioAnalysis>,
    phases: Option<Box<Phases>>,
}

fn measure(path: &Path, before: bool, stage: Stage, profile: bool) -> Measurement {
    let mut accesses = Accesses::default();
    let mut phases = profile.then(|| Box::new(Phases::default()));
    let start = Instant::now();
    let open_start = profile.then(Instant::now);
    let opened = File::open(path);
    if let (Some(phases), Some(start)) = (&mut phases, open_start) {
        phases.open = start.elapsed();
    }
    let result = opened.and_then(|mut file| {
        let analysis_start = profile.then(Instant::now);
        let result = {
            let mut source = CountedSource {
                inner: &mut file,
                accesses: &mut accesses,
                phases: phases.as_deref_mut(),
            };
            read_variant(stage, before, &mut source)
        };
        if let (Some(phases), Some(start)) = (&mut phases, analysis_start) {
            phases.analysis = start
                .elapsed()
                .saturating_sub(phases.read + phases.seek + phases.position);
        }
        let close_start = profile.then(Instant::now);
        drop(file);
        if let (Some(phases), Some(start)) = (&mut phases, close_start) {
            phases.close = start.elapsed();
        }
        result
    });
    let elapsed = start.elapsed();
    Measurement {
        elapsed,
        accesses,
        result,
        phases,
    }
}

#[derive(Default)]
struct Group {
    files: usize,
    elapsed: Duration,
    accesses: Accesses,
    phases: Phases,
}

struct Pass {
    measurements: Vec<Measurement>,
    total: Group,
    groups: BTreeMap<String, Group>,
}

impl Pass {
    fn new(count: usize) -> Self {
        Self {
            measurements: Vec::with_capacity(count),
            total: Group::default(),
            groups: BTreeMap::new(),
        }
    }

    fn push(&mut self, measurement: Measurement) {
        // Toute la comptabilité est effectuée après l'arrêt du chronomètre.
        let category = match &measurement.result {
            Ok(analysis) => format!("{:?}", analysis.format),
            Err(error) => format!("Erreur({:?})", error.kind()),
        };
        for group in [&mut self.total, self.groups.entry(category).or_default()] {
            group.files += 1;
            group.elapsed += measurement.elapsed;
            group.accesses.add(measurement.accesses);
            if let Some(phases) = &measurement.phases {
                group.phases.add(**phases);
            }
        }
        self.measurements.push(measurement);
    }
}

fn measure_pair(
    paths: &[PathBuf],
    round: usize,
    label: &str,
    stage: Stage,
    profile: bool,
) -> (Pass, Pass) {
    let mut before = Pass::new(paths.len());
    let mut after = Pass::new(paths.len());
    let start = Instant::now();
    let mut update = start;
    println!("[{label}] 0/{} fichiers", paths.len());
    for (index, path) in paths.iter().enumerate() {
        if (index + round) % 2 == 0 {
            before.push(measure(path, true, stage, profile));
            after.push(measure(path, false, stage, profile));
        } else {
            after.push(measure(path, false, stage, profile));
            before.push(measure(path, true, stage, profile));
        }
        if update.elapsed() >= Duration::from_secs(1) || index + 1 == paths.len() {
            println!(
                "[{label}] {}/{} fichiers ({:.1} %) | {:.1} s",
                index + 1,
                paths.len(),
                (index + 1) as f64 * 100.0 / paths.len() as f64,
                start.elapsed().as_secs_f64()
            );
            update = Instant::now();
        }
    }
    (before, after)
}

pub(super) fn same_result(
    left: &io::Result<AudioAnalysis>,
    right: &io::Result<AudioAnalysis>,
) -> bool {
    match (left, right) {
        (Ok(left), Ok(right)) => left == right,
        (Err(left), Err(right)) => {
            left.kind() == right.kind()
                && left.raw_os_error() == right.raw_os_error()
                && left.to_string() == right.to_string()
        }
        _ => false,
    }
}

#[derive(Default)]
struct Validation {
    stage: Stage,
    incomplete: usize,
    result_differences: usize,
    access_differences: usize,
    unexpected_access_differences: usize,
    unstable: usize,
    files: BTreeSet<usize>,
    details: Vec<String>,
}

impl Validation {
    fn check(
        &mut self,
        paths: &[PathBuf],
        round: &str,
        before: &Pass,
        after: &Pass,
        reference: Option<(&Pass, &Pass)>,
    ) {
        if before.measurements.len() != paths.len()
            || after.measurements.len() != paths.len()
            || reference.is_some_and(|(old, new)| {
                old.measurements.len() != paths.len() || new.measurements.len() != paths.len()
            })
        {
            self.incomplete += 1;
            self.details.push(format!(
                "{round} : passage incomplet ; attendus {}, AVANT {}, APRÈS {}",
                paths.len(),
                before.measurements.len(),
                after.measurements.len()
            ));
            return;
        }
        for (index, (old, new)) in before
            .measurements
            .iter()
            .zip(&after.measurements)
            .enumerate()
        {
            let results_differ = !same_result(&old.result, &new.result);
            let accesses_differ = old.accesses != new.accesses;
            let unexpected_accesses = !self.stage.valid_accesses(old.accesses, new.accesses);
            let unstable = reference.is_some_and(|(ref_before, ref_after)| {
                [
                    &ref_before.measurements[index],
                    &ref_after.measurements[index],
                ]
                .into_iter()
                .zip([old, new])
                .any(|(reference, current)| {
                    !same_result(&reference.result, &current.result)
                        || reference.accesses != current.accesses
                })
            });
            self.result_differences += usize::from(results_differ);
            self.access_differences += usize::from(accesses_differ);
            self.unexpected_access_differences += usize::from(unexpected_accesses);
            self.unstable += usize::from(unstable);
            if results_differ || unexpected_accesses || unstable {
                self.files.insert(index);
                self.details.push(format!("{round} | {}\n  AVANT : {:?}\n  APRÈS : {:?}\n  Accès AVANT : {:?}\n  Accès APRÈS : {:?}\n  Instabilité entre passages : {unstable}", paths[index].display(), old.result, new.result, old.accesses, new.accesses));
            }
        }
    }

    fn passed(&self) -> bool {
        self.incomplete == 0 && self.files.is_empty()
    }
}

pub(super) fn median(mut values: Vec<Duration>) -> Duration {
    values.sort();
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        values[middle - 1] + (values[middle] - values[middle - 1]) / 2
    } else {
        values[middle]
    }
}

pub(super) fn gain(before: Duration, after: Duration) -> String {
    if before.is_zero() {
        "n/a".into()
    } else {
        format!(
            "{:+.2} %",
            100.0 * (before.as_secs_f64() - after.as_secs_f64()) / before.as_secs_f64()
        )
    }
}

fn write_summary(
    output: &mut impl Write,
    before: &[Pass],
    after: &[Pass],
    validation: &Validation,
) -> io::Result<()> {
    let old_time = median(before.iter().map(|pass| pass.total.elapsed).collect());
    let new_time = median(after.iter().map(|pass| pass.total.elapsed).collect());
    writeln!(output, "AVANT : temps total médian {old_time:?}")?;
    writeln!(output, "APRÈS : temps total médian {new_time:?}")?;
    for (label, passes) in [("AVANT", before), ("APRÈS", after)] {
        let minimum = passes.iter().map(|pass| pass.total.elapsed).min().unwrap();
        let maximum = passes.iter().map(|pass| pass.total.elapsed).max().unwrap();
        writeln!(
            output,
            "  {label} : min {minimum:?} ; max {maximum:?} ; accès du premier passage {:?}",
            passes[0].total.accesses
        )?;
    }
    writeln!(
        output,
        "Gain de temps : {} (positif = amélioration, négatif = ralentissement)",
        gain(old_time, new_time)
    )?;
    writeln!(
        output,
        "Résultats différents AVANT/APRÈS, préparation, six mesures et profilage : {}",
        validation.result_differences
    )?;
    writeln!(
        output,
        "Accès différents AVANT/APRÈS : {}",
        validation.access_differences
    )?;
    writeln!(
        output,
        "Accès inattendus : {}",
        validation.unexpected_access_differences
    )?;
    if validation.stage == Stage::Io {
        writeln!(
            output,
            "V2 : la variation du nombre de lectures est attendue ; résultats, octets, seek et positions doivent rester identiques."
        )?;
    }
    writeln!(
        output,
        "Instabilités par rapport à la préparation : {}",
        validation.unstable
    )?;
    writeln!(
        output,
        "Fichiers avec régression ou instabilité : {}",
        validation.files.len()
    )?;
    writeln!(output, "Passages incomplets : {}", validation.incomplete)?;
    writeln!(
        output,
        "Validation {} : {}",
        validation.stage.label(),
        if validation.passed() {
            "OK — zéro régression observée"
        } else {
            "ÉCHEC — résultats ou accès modifiés/instables"
        }
    )?;
    writeln!(
        output,
        "Profil par résultat : temps médians indépendants sur six passages ; compteurs du premier passage."
    )?;
    let categories: BTreeSet<_> = before
        .iter()
        .chain(after)
        .flat_map(|pass| pass.groups.keys().cloned())
        .collect();
    for category in categories {
        writeln!(output, "  {category}")?;
        let mut times = Vec::new();
        for (label, passes) in [("AVANT", before), ("APRÈS", after)] {
            let time = median(
                passes
                    .iter()
                    .map(|pass| {
                        pass.groups
                            .get(&category)
                            .map_or(Duration::ZERO, |group| group.elapsed)
                    })
                    .collect(),
            );
            let empty = Group::default();
            let group = passes[0].groups.get(&category).unwrap_or(&empty);
            writeln!(
                output,
                "    {label} : {} fichiers ; {time:?} ; {} octets ; {} lectures ; {} seek ; {} demandes de position",
                group.files,
                group.accesses.bytes,
                group.accesses.reads,
                group.accesses.seeks,
                group.accesses.positions
            )?;
            times.push(time);
        }
        writeln!(output, "    Gain : {}", gain(times[0], times[1]))?;
    }
    Ok(())
}

fn run(directory: &Path, log_directory: &Path) -> io::Result<PathBuf> {
    run_stage(directory, log_directory, Stage::Cpu)
}

fn write_phases(output: &mut impl Write, before: &Pass, after: &Pass) -> io::Result<()> {
    writeln!(
        output,
        "\nProfilage détaillé séparé, un passage par version ; hors médianes et gains globaux."
    )?;
    writeln!(
        output,
        "Temps de Read/Seek/position = durées des appels sous-jacents, pas trafic physique. Reste analyse = calculs, allocations et instrumentation, pas CPU pur."
    )?;
    let categories: BTreeSet<_> = before
        .groups
        .keys()
        .chain(after.groups.keys())
        .cloned()
        .collect();
    for category in std::iter::once(None).chain(categories.iter().map(Some)) {
        writeln!(output, "  {}", category.map_or("TOTAL", String::as_str))?;
        for (label, pass) in [("AVANT", before), ("APRÈS", after)] {
            let empty = Group::default();
            let group = category.map_or(&pass.total, |category| {
                pass.groups.get(category).unwrap_or(&empty)
            });
            let p = group.phases;
            writeln!(
                output,
                "    {label} : ouverture {:?} ; lectures {:?} ; seek {:?} ; position {:?} ; reste analyse {:?} ; fermeture {:?} ; hors phases {:?}",
                p.open,
                p.read,
                p.seek,
                p.position,
                p.analysis,
                p.close,
                group.elapsed.saturating_sub(p.accounted())
            )?;
        }
    }
    Ok(())
}

fn run_stage(directory: &Path, log_directory: &Path, stage: Stage) -> io::Result<PathBuf> {
    let mut paths = Vec::new();
    let start = Instant::now();
    let mut update = start;
    println!(
        "Comparaison AVANT/APRÈS {} : {}",
        stage.label(),
        directory.display()
    );
    collect_audio_files_with_progress(directory, &mut paths, &mut |count| {
        if update.elapsed() >= Duration::from_secs(1) {
            println!(
                "[Recensement] {count} fichiers | {:.1} s",
                start.elapsed().as_secs_f64()
            );
            update = Instant::now();
        }
    })?;
    paths.sort();
    if paths.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Dossier vide"));
    }
    println!(
        "{} fichiers ; référence figée et lecteur optimisé ; aucun filtre d'extension.",
        paths.len()
    );
    println!(
        "Préparation du cache puis six passages, ordre alterné par fichier et par passage. Mesure instrumentée, pas à froid."
    );
    let (reference_before, reference_after) = measure_pair(&paths, 0, "Préparation", stage, false);
    let mut validation = Validation {
        stage,
        ..Default::default()
    };
    validation.check(
        &paths,
        "Préparation",
        &reference_before,
        &reference_after,
        None,
    );
    let mut before_passes = Vec::new();
    let mut after_passes = Vec::new();
    for round in 1..=SAMPLES {
        let label = format!("Passage {round}/{SAMPLES}");
        let (before, after) = measure_pair(&paths, round, &label, stage, false);
        validation.check(
            &paths,
            &label,
            &before,
            &after,
            Some((&reference_before, &reference_after)),
        );
        before_passes.push(before);
        after_passes.push(after);
    }
    // Les horodatages de chaque opération ne perturbent pas la mesure du gain.
    let (profile_before, profile_after) =
        measure_pair(&paths, SAMPLES + 1, "Profilage détaillé", stage, true);
    validation.check(
        &paths,
        "Profilage détaillé",
        &profile_before,
        &profile_after,
        Some((&reference_before, &reference_after)),
    );
    fs::create_dir_all(log_directory)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = log_directory.join(format!(
        "audio-optimization-{stamp}-{}.log",
        std::process::id()
    ));
    let mut log = BufWriter::new(File::options().write(true).create_new(true).open(&path)?);
    writeln!(
        log,
        "Comparaison AVANT/APRÈS — optimisation {}",
        stage.label()
    )?;
    writeln!(
        log,
        "Dossier : {}\nFichiers : {}",
        directory.display(),
        paths.len()
    )?;
    writeln!(
        log,
        "Références figées le 20 octobre 2026 : v1 CPU contre ancien calcul MPEG/AC-3 ; v2 lectures contre lecteur après optimisation CPU. Autres détecteurs, tags et lecteurs de conteneurs partagés, inchangés dans ces étapes."
    )?;
    writeln!(
        log,
        "Ouverture, lectures, analyse et fermeture incluses. Collecte, comptabilité et affichage exclus. Même instrumentation pour les deux versions ; cache préparé, aucun vidage du cache système/réseau."
    )?;
    writeln!(
        log,
        "Lectures = appels Read/read_vectored, y compris EOF/erreurs ; seek et stream_position comptés séparément ; octets retournés, pas trafic physique."
    )?;
    writeln!(
        log,
        "Contrôle de chaque paire : format, confiance, codec, erreurs (kind/code/message), octets, seek et positions identiques. Le nombre de lectures doit aussi rester identique en v1 ; sa variation est attendue en v2. Stabilité de chaque version entre préparation, mesures et profilage requise. Les erreurs déjà présentes restent des résultats de référence."
    )?;
    write_summary(&mut log, &before_passes, &after_passes, &validation)?;
    write_phases(&mut log, &profile_before, &profile_after)?;
    writeln!(log, "\nTemps et accès totaux de chaque passage :")?;
    for (index, (before, after)) in before_passes.iter().zip(&after_passes).enumerate() {
        writeln!(
            log,
            "  Passage {} : AVANT {:?} {:?} ; APRÈS {:?} {:?}",
            index + 1,
            before.total.elapsed,
            before.total.accesses,
            after.total.elapsed,
            after.total.accesses
        )?;
    }
    writeln!(log, "\nÉcarts détaillés :")?;
    for detail in &validation.details {
        writeln!(log, "{detail}")?;
    }
    writeln!(log, "\nRésultats complets du premier passage mesuré :")?;
    for (index, (before, after)) in before_passes[0]
        .measurements
        .iter()
        .zip(&after_passes[0].measurements)
        .enumerate()
    {
        writeln!(
            log,
            "{}\n  AVANT : {:?}\n  APRÈS : {:?}\n  Accès AVANT : {:?}\n  Accès APRÈS : {:?}",
            paths[index].display(),
            before.result,
            after.result,
            before.accesses,
            after.accesses
        )?;
    }
    log.flush()?;
    write_summary(
        &mut io::stdout().lock(),
        &before_passes,
        &after_passes,
        &validation,
    )?;
    write_phases(&mut io::stdout().lock(), &profile_before, &profile_after)?;
    println!("Rapport AVANT/APRÈS : {}", path.display());
    if !validation.passed() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Validation AVANT/APRÈS en échec ; voir le rapport",
        ));
    }
    Ok(path)
}

pub fn compare_optimizations(directory: impl AsRef<Path>) -> io::Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"));
    let logs = backend.join("logs");
    run(directory.as_ref(), &logs).map(|_| ())
}

pub fn compare_io_optimizations(directory: impl AsRef<Path>) -> io::Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"));
    let logs = backend.join("logs");
    run_stage(directory.as_ref(), &logs, Stage::Io).map(|_| ())
}

pub(super) fn measure_current(path: &Path) -> Measurement {
    measure(path, false, Stage::Io, false)
}

#[cfg(test)]
#[path = "optimization_comparison_tests.rs"]
mod tests;
