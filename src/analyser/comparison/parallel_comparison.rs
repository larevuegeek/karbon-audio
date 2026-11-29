//! Comparaison du temps mural du lecteur v2 avec 1, 2 et 4 fichiers simultanés.
//! Le lecteur et ses vérifications restent identiques dans tous les modes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::optimization_comparison::{
    Accesses, Measurement, gain, measure_current, median, same_result,
};
use crate::analyser::collect_audio_files_with_progress;
use crate::analyser::parallel_audio_scan::scan_files;

const WORKERS: [usize; 3] = [1, 2, 4];
// Chaque mode apparaît deux fois à chacune des trois positions.
const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

struct Scan {
    wall: Duration,
    results: Vec<Measurement>,
}

#[derive(Clone, Copy, Default)]
struct Metrics {
    wall: Duration,
    cumulative: Duration,
    accesses: Accesses,
}

impl Scan {
    fn metrics(&self) -> Metrics {
        let mut metrics = Metrics {
            wall: self.wall,
            ..Default::default()
        };
        for result in &self.results {
            metrics.cumulative += result.elapsed;
            metrics.accesses.add(result.accesses);
        }
        metrics
    }
}

fn measure_scan(paths: &[PathBuf], workers: usize, label: &str) -> io::Result<Scan> {
    let start = Instant::now();
    let mut update = start;
    let mut last_done = None;
    let results = scan_files(paths, workers, &measure_current, &mut |done, total| {
        if last_done.is_none()
            || update.elapsed() >= Duration::from_secs(1)
            || (done == total && last_done != Some(done))
        {
            println!(
                "[{label}] {done}/{total} fichiers ({:.1} %) | {:.1} s",
                if total == 0 {
                    100.0
                } else {
                    done as f64 * 100.0 / total as f64
                },
                start.elapsed().as_secs_f64()
            );
            update = Instant::now();
            last_done = Some(done);
        }
    })?;
    // Création/jonction des threads, distribution et collecte font partie du temps mural.
    let wall = start.elapsed();
    Ok(Scan { wall, results })
}

#[derive(Default)]
struct Audit {
    incomplete: usize,
    result_differences: usize,
    access_differences: usize,
    files: BTreeSet<usize>,
    details: Vec<String>,
}

impl Audit {
    fn check(&mut self, paths: &[PathBuf], label: &str, reference: &Scan, current: &Scan) {
        if reference.results.len() != paths.len() || current.results.len() != paths.len() {
            self.incomplete += 1;
            self.details.push(format!(
                "{label} : résultats incomplets, attendus {}, référence {}, obtenus {}",
                paths.len(),
                reference.results.len(),
                current.results.len()
            ));
            return;
        }
        for (index, (expected, actual)) in
            reference.results.iter().zip(&current.results).enumerate()
        {
            let different_result = !same_result(&expected.result, &actual.result);
            let different_accesses = expected.accesses != actual.accesses;
            self.result_differences += usize::from(different_result);
            self.access_differences += usize::from(different_accesses);
            if different_result || different_accesses {
                self.files.insert(index);
                self.details.push(format!("{label} | {}\n  Référence : {:?}\n  Obtenu : {:?}\n  Accès référence : {:?}\n  Accès obtenus : {:?}", paths[index].display(), expected.result, actual.result, expected.accesses, actual.accesses));
            }
        }
    }

    fn passed(&self) -> bool {
        self.incomplete == 0 && self.files.is_empty()
    }
}

fn write_summary(
    output: &mut impl Write,
    metrics: &[Vec<Metrics>; 3],
    audit: &Audit,
    files: usize,
) -> io::Result<()> {
    let reference = median(metrics[0].iter().map(|pass| pass.wall).collect());
    writeln!(
        output,
        "\nTemps muraux : médianes de six passages ; min/max entre parenthèses."
    )?;
    for (index, workers) in WORKERS.into_iter().enumerate() {
        let passes = &metrics[index];
        let wall = median(passes.iter().map(|pass| pass.wall).collect());
        let minimum = passes.iter().map(|pass| pass.wall).min().unwrap();
        let maximum = passes.iter().map(|pass| pass.wall).max().unwrap();
        let cumulative = median(passes.iter().map(|pass| pass.cumulative).collect());
        let throughput = if wall.is_zero() {
            0.0
        } else {
            files as f64 / wall.as_secs_f64()
        };
        writeln!(
            output,
            "  {workers} fichier(s) simultané(s) : {wall:?} (min {minimum:?}, max {maximum:?}) ; gain {} ; {throughput:.1} fichiers/s",
            gain(reference, wall)
        )?;
        writeln!(
            output,
            "    Durées par fichier cumulées : médiane {cumulative:?}, pas du temps mural ni du CPU pur."
        )?;
        writeln!(
            output,
            "    Accès du premier passage : {:?}",
            passes[0].accesses
        )?;
    }
    writeln!(
        output,
        "Résultats différents depuis la référence séquentielle : {}",
        audit.result_differences
    )?;
    writeln!(
        output,
        "Accès différents depuis la référence séquentielle : {}",
        audit.access_differences
    )?;
    writeln!(
        output,
        "Fichiers avec régression ou instabilité : {}",
        audit.files.len()
    )?;
    writeln!(output, "Passages incomplets : {}", audit.incomplete)?;
    writeln!(
        output,
        "Validation parallèle : {}",
        if audit.passed() {
            "OK — zéro régression observée"
        } else {
            "ÉCHEC — résultats ou accès modifiés/instables"
        }
    )?;
    Ok(())
}

fn benchmark(paths: &[PathBuf], log: &mut impl Write) -> io::Result<bool> {
    let reference = measure_scan(paths, 1, "Préparation séquentielle / référence")?;
    let mut audit = Audit::default();
    audit.check(paths, "Référence", &reference, &reference);
    let mut counts = BTreeMap::new();
    for result in &reference.results {
        let label = match &result.result {
            Ok(analysis) => format!("{:?}", analysis.format),
            Err(error) => format!("Erreur({:?})", error.kind()),
        };
        *counts.entry(label).or_insert(0usize) += 1;
    }
    writeln!(log, "Bilan de la référence séquentielle :")?;
    for (result, count) in counts {
        writeln!(log, "  {result} : {count}")?;
    }
    for workers in [2, 4] {
        let label = format!("Préparation / {workers} fichiers simultanés");
        let scan = measure_scan(paths, workers, &label)?;
        audit.check(paths, &label, &reference, &scan);
    }

    let mut metrics: [Vec<Metrics>; 3] = std::array::from_fn(|_| Vec::with_capacity(ORDERS.len()));
    let mut first: [Option<Scan>; 3] = std::array::from_fn(|_| None);
    for (round, order) in ORDERS.iter().enumerate() {
        for &index in order {
            let workers = WORKERS[index];
            let label = format!(
                "Série {}/{} / {workers} fichiers simultanés",
                round + 1,
                ORDERS.len()
            );
            let scan = measure_scan(paths, workers, &label)?;
            audit.check(paths, &label, &reference, &scan);
            let measured = scan.metrics();
            writeln!(
                log,
                "{label} : temps mural {:?} ; durées fichier cumulées {:?} ; {:?}",
                measured.wall, measured.cumulative, measured.accesses
            )?;
            metrics[index].push(measured);
            if first[index].is_none() {
                first[index] = Some(scan);
            }
        }
    }
    write_summary(log, &metrics, &audit, paths.len())?;
    writeln!(log, "\nÉcarts détaillés :")?;
    for detail in &audit.details {
        writeln!(log, "{detail}")?;
    }
    writeln!(
        log,
        "\nRésultats complets : référence de préparation et premier passage mesuré de chaque mode."
    )?;
    for (index, path) in paths.iter().enumerate() {
        let expected = &reference.results[index];
        writeln!(
            log,
            "{}\n  Référence : {:?}\n  Accès référence : {:?}",
            path.display(),
            expected.result,
            expected.accesses
        )?;
        for (mode, workers) in WORKERS.into_iter().enumerate() {
            let actual = &first[mode].as_ref().unwrap().results[index];
            writeln!(
                log,
                "  {workers} simultané(s) : {:?}\n  Accès : {:?}",
                actual.result, actual.accesses
            )?;
        }
    }
    write_summary(&mut io::stdout().lock(), &metrics, &audit, paths.len())?;
    Ok(audit.passed())
}

fn run(directory: &Path, log_directory: &Path) -> io::Result<PathBuf> {
    let mut paths = Vec::new();
    let start = Instant::now();
    let mut update = start;
    println!("Comparaison séquentiel / 2 / 4 : {}", directory.display());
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
        "{} fichiers, même lecteur v2 et même instrumentation dans les trois modes.",
        paths.len()
    );
    println!(
        "Préparation de chaque mode, puis six séries à ordre équilibré. Le temps mural inclut distribution, collecte et progression légère. Cache préparé, mesure hors accès à froid."
    );
    fs::create_dir_all(log_directory)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = log_directory.join(format!("audio-parallel-{stamp}-{}.log", std::process::id()));
    let mut log = BufWriter::new(File::options().write(true).create_new(true).open(&path)?);
    writeln!(
        log,
        "Comparaison séquentiel / 2 / 4 fichiers simultanés — lecteur v2 identique"
    )?;
    writeln!(
        log,
        "Dossier : {}\nFichiers : {}",
        directory.display(),
        paths.len()
    )?;
    writeln!(
        log,
        "Même liste triée, sans filtre d'extension. Séquentiel : boucle directe. Parallèle : au plus 2 ou 4 travailleurs ; un fichier par travailleur, fermé avant le résultat suivant. Résultats restitués dans l'ordre de la liste."
    )?;
    writeln!(
        log,
        "Référence séquentielle et préparation de chaque mode, puis six permutations : {:?}. Chaque mode apparaît deux fois à chaque position. Cache système/réseau non vidé ; pas une mesure à froid.",
        ORDERS.map(|order| order.map(|index| WORKERS[index]))
    )?;
    writeln!(
        log,
        "Gain calculé sur le TEMPS MURAL de chaque scan : ouverture, lecture, analyse, fermeture, création/jonction des threads, file et collecte des résultats, progression légère incluses. Parcours initial, statistiques, validations et écriture du rapport exclus."
    )?;
    writeln!(
        log,
        "Durées par fichier cumulées affichées séparément : elles se chevauchent en parallèle et ne mesurent pas le gain. Appels Read/seek/position et octets retournés comptés, pas trafic physique du stockage."
    )?;
    writeln!(
        log,
        "Contrôle de chaque fichier dans chaque préparation/passage face à la référence : format, confiance, codec, erreurs (type/code/message), octets et nombres d'appels identiques. Les erreurs déjà présentes sont conservées. Un écart ou une instabilité fait échouer la validation."
    )?;
    log.flush()?;
    let outcome = benchmark(&paths, &mut log);
    if let Err(error) = &outcome {
        writeln!(log, "\nÉCHEC d'exécution : {error}")?;
    }
    log.flush()?;
    println!("Rapport séquentiel / parallèle : {}", path.display());
    match outcome {
        Ok(true) => Ok(path),
        Ok(false) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Validation séquentiel/parallèle en échec ; voir le rapport",
        )),
        Err(error) => Err(error),
    }
}

pub fn compare_parallel_detection(directory: impl AsRef<Path>) -> io::Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"));
    run(
        directory.as_ref(),
        &backend.join("logs"),
    )
    .map(|_| ())
}

#[cfg(test)]
#[path = "parallel_comparison_tests.rs"]
mod tests;
