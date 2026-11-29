//! Banc de l'écriture des tags, sur des **copies** : chaque fichier échantillonné est copié
//! dans `scratch`, puis
//!
//! 1. ses tags sont réécrits sans changement : ils doivent se relire à l'identique ;
//! 2. le titre est modifié, un champ ajouté, un autre retiré : la relecture (et ffprobe pour
//!    le titre) doit le montrer, le reste étant inchangé ;
//! 3. le fichier est réécrit de force (`force_rewrite`) : mêmes vérifications.
//!
//! À chaque étape, l'empreinte MD5 de l'audio décodé doit rester celle de l'original. Les
//! originaux ne sont jamais ouverts en écriture.

use super::tags_comparison::ffprobe_title;
use crate::decoder::md5::Md5;
use crate::decoder::{AudioPlanes, DecoderOptions, open_audio_decoder};
use crate::tags::{PictureData, TagKey, Tags, WriteOptions, WriteOutcome, load_picture, read_tags, write_tags};
use crate::util::collect_audio::collect_audio_files_with_progress;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct TagWritingOptions {
    pub scratch: PathBuf,
    pub ffprobe: Option<PathBuf>,
    pub per_group: Option<usize>,
    pub extensions: Vec<String>,
}

/// Empreinte de l'audio décodé.
fn audio_digest(path: &Path) -> io::Result<[u8; 16]> {
    let mut decoder = open_audio_decoder(path, DecoderOptions::default())?;
    let mut md5 = Md5::new();
    while let Some(block) = decoder.next_block()? {
        let channels = usize::from(block.spec.channels);
        for channel in 0..channels {
            match block.planes {
                AudioPlanes::Int(_) => {
                    for sample in &block.int_plane(channel).unwrap_or(&[])[..block.frames] {
                        md5.update(&sample.to_le_bytes());
                    }
                }
                AudioPlanes::Float(_) => {
                    for sample in &block.float_plane(channel).unwrap_or(&[])[..block.frames] {
                        md5.update(&sample.to_bits().to_le_bytes());
                    }
                }
                AudioPlanes::Dsd(_) => md5.update(&block.dsd_plane(channel).unwrap_or(&[])[..block.frames / 8]),
            }
        }
    }
    Ok(md5.finish())
}

/// Forme comparable des tags : champs triés, images par contenu.
fn canonical(path: &Path, tags: &Tags) -> io::Result<String> {
    let mut items: Vec<String> = tags.items().iter().map(|item| format!("{}={:?}", item.key.name(), item.values)).collect();
    items.sort();
    let mut file = fs::File::open(path)?;
    let mut pictures = Vec::new();
    for picture in &tags.pictures {
        let bytes = match &picture.data {
            PictureData::Loaded(bytes) => bytes.clone(),
            PictureData::Deferred { .. } => load_picture(&mut file, picture)?,
        };
        let mut md5 = Md5::new();
        md5.update(&bytes);
        pictures.push(format!("{:?} {} {:?} {:02x?}", picture.kind, picture.mime, picture.description, md5.finish()));
    }
    pictures.sort();
    Ok(format!("{}\n{}", items.join("\n"), pictures.join("\n")))
}

fn first_difference(before: &str, after: &str) -> String {
    let (before, after): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let missing: Vec<&&str> = before.iter().filter(|line| !after.contains(line)).take(3).collect();
    let extra: Vec<&&str> = after.iter().filter(|line| !before.contains(line)).take(3).collect();
    format!("perdus {missing:?}, nouveaux {extra:?}")
}

#[derive(Default)]
struct Group {
    files: usize,
    ok: usize,
    skipped: usize,
    failures: usize,
    outcomes: BTreeMap<String, usize>,
    write_time: Duration,
}

const EDITED_TITLE: &str = "Titre modifié ✓ karbon";

/// Une étape : écrit `tags`, vérifie audio et relecture.
fn step(copy: &Path, tags: &Tags, options: &WriteOptions, digest: &[u8; 16], expected: &str, group: &mut Group) -> Result<(), String> {
    let started = Instant::now();
    let outcome = write_tags(copy, tags, options).map_err(|error| format!("écriture : {error}"))?;
    group.write_time += started.elapsed();
    *group.outcomes.entry(format!("{outcome:?}")).or_default() += 1;
    if options.force_rewrite && outcome != WriteOutcome::Rewritten {
        return Err("réécriture forcée non faite".into());
    }
    let after = read_tags(copy).map_err(|error| format!("relecture : {error}"))?;
    let after = canonical(copy, &after).map_err(|error| format!("images : {error}"))?;
    if after != expected {
        return Err(format!("tags relus différents : {}", first_difference(expected, &after)));
    }
    let new_digest = audio_digest(copy).map_err(|error| format!("décodage après écriture : {error}"))?;
    if &new_digest != digest {
        return Err("audio modifié".into());
    }
    Ok(())
}

fn check_file(original: &Path, copy: &Path, ffprobe: &Path, group: &mut Group) -> Result<bool, String> {
    fs::copy(original, copy).map_err(|error| format!("copie : {error}"))?;
    let digest = match audio_digest(copy) {
        Ok(digest) => digest,
        Err(_) => return Ok(false), // Non décodable : hors banc.
    };
    let tags = read_tags(copy).map_err(|error| format!("lecture : {error}"))?;
    let expected = canonical(copy, &tags).map_err(|error| format!("images : {error}"))?;
    match write_tags(copy, &tags, &WriteOptions::default()) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => return Ok(false),
        Err(error) => return Err(format!("écriture : {error}")),
        Ok(_) => {}
    }
    // Étape 1 refaite proprement (la première écriture a pu normaliser) : relue identique ?
    let normalized = read_tags(copy).map_err(|error| format!("relecture : {error}"))?;
    let normalized_form = canonical(copy, &normalized).map_err(|error| format!("images : {error}"))?;
    if normalized_form != expected {
        return Err(format!("tags inchangés relus différents : {}", first_difference(&expected, &normalized_form)));
    }
    if audio_digest(copy).map_err(|error| format!("décodage : {error}"))? != digest {
        return Err("audio modifié par l'écriture inchangée".into());
    }

    // Étape 2 : modification.
    let mut edited = normalized.clone();
    edited.set(TagKey::Title, EDITED_TITLE);
    edited.set(TagKey::Native("KARBON_TEST".into()), "valeur");
    edited.remove(&TagKey::Comment);
    let mut expected_tags = edited.clone();
    expected_tags.pictures = normalized.pictures.clone();
    let expected = canonical(copy, &expected_tags).map_err(|error| format!("images : {error}"))?;
    step(copy, &edited, &WriteOptions::default(), &digest, &expected, group)?;
    if let Some(title) = ffprobe_title(ffprobe, copy)
        && title != EDITED_TITLE
    {
        return Err(format!("ffprobe lit le titre {title:?}"));
    }

    // Étape 3 : réécriture forcée.
    let reread = read_tags(copy).map_err(|error| format!("relecture : {error}"))?;
    step(copy, &reread, &WriteOptions { force_rewrite: true, ..WriteOptions::default() }, &digest, &expected, group)?;
    Ok(true)
}

pub fn compare_tag_writing(directory: impl AsRef<Path>, options: &TagWritingOptions) -> io::Result<()> {
    let ffprobe = options.ffprobe.clone().unwrap_or_else(|| PathBuf::from("ffprobe"));
    fs::create_dir_all(&options.scratch)?;
    let mut paths = Vec::new();
    collect_audio_files_with_progress(directory.as_ref(), &mut paths, &mut |_| {})?;
    paths.sort();
    let mut by_extension: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for path in paths {
        let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
        if options.extensions.is_empty() || options.extensions.iter().any(|wanted| wanted.eq_ignore_ascii_case(&extension)) {
            by_extension.entry(extension).or_default().push(path);
        }
    }
    let mut log = String::new();
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for (extension, paths) in &by_extension {
        let count = options.per_group.map_or(paths.len(), |limit| paths.len().min(limit));
        let step_size = (paths.len() as f64 / count.max(1) as f64).max(1.0);
        for index in 0..count {
            let original = &paths[((index as f64) * step_size) as usize];
            eprint!("\r[{}/{count}] {extension:<6}", index + 1);
            let group = groups.entry(extension.clone()).or_default();
            group.files += 1;
            let copy = options.scratch.join(format!("karbon-writing-{index}.{extension}"));
            match check_file(original, &copy, &ffprobe, group) {
                Ok(true) => group.ok += 1,
                Ok(false) => group.skipped += 1,
                Err(message) => {
                    group.failures += 1;
                    let _ = writeln!(log, "échec | {} | {message}", original.display());
                }
            }
            let _ = fs::remove_file(&copy);
        }
        eprintln!();
    }
    let mut report = String::from("# Écriture des tags (copies)\n\n");
    for (extension, group) in &groups {
        let _ = writeln!(
            report,
            "{extension} : {} fichiers, {} réussis, {} échecs, {} hors banc, écritures {:?}, {:.2?} d'écriture",
            group.files, group.ok, group.failures, group.skipped, group.outcomes, group.write_time
        );
    }
    print!("{report}");
    fs::create_dir_all("logs")?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_secs());
    let path = format!("logs/tags-writing-{stamp}.log");
    fs::write(&path, format!("{report}\n## Détail\n\n{log}"))?;
    println!("Rapport : {path}");
    Ok(())
}
