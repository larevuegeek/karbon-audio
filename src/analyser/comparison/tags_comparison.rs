//! Banc des métadonnées : nos tags principaux et nos propriétés audio face à ce qu'ffprobe
//! lit, fichier par fichier. FFmpeg reste un outil externe, lancé comme processus.
//!
//! Propriétés comparées (premier flux audio) : fréquence (DSD : la nôtre est en bits,
//! FFmpeg la divise par 8), canaux, profondeur des formats sans perte, durée à 0,2 % ou
//! 50 ms près (1 % pour une durée estimée d'après le débit). La durée des DSF n'est pas
//! comparée : FFmpeg la déduit de la taille du fichier, ID3 et pochette compris, quand le
//! nombre d'échantillons de l'en-tête la donne exactement.
//!
//! Champs comparés : titre, artiste, album, artiste de l'album, compositeur, genre, année,
//! numéros de piste et de disque. FFmpeg réunit les valeurs multiples par `;` ; une valeur
//! égale à l'une des nôtres ou à nos valeurs réunies compte comme identique.

use crate::decoder::SampleFormat;
use crate::metadata::{AudioProperties, read_metadata};
use crate::source::format::AudioFileFormat;
use crate::tags::{TagKey, Tags};
use crate::util::collect_audio::collect_audio_files_with_progress;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct TagComparisonOptions {
    pub ffprobe: Option<PathBuf>,
    pub per_group: Option<usize>,
    pub extensions: Vec<String>,
}

const FIELDS: [&str; 9] = ["title", "artist", "album", "album_artist", "composer", "genre", "year", "track", "disc"];

/// Valeurs des objets `"tags": { … }` d'ffprobe : ceux du format d'abord, puis ceux des flux
/// dans l'ordre (Ogg range les commentaires dans le flux audio ; le titre d'un flux image est
/// la description de la pochette). Une clé déjà vue n'est pas remplacée.
fn parse_tags_json(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let format = text.find("\"format\"").unwrap_or(text.len());
    for mut rest in [&text[format..], &text[..format]] {
        while let Some(start) = rest.find("\"tags\"") {
            let Some(open) = rest[start..].find('{') else { break };
            let object = &rest[start + open + 1..];
            parse_tags_object(object, &mut map);
            rest = object;
        }
    }
    map
}

/// Objet JSON plat de chaînes, à partir de l'accolade ouvrante.
fn parse_tags_object(text: &str, map: &mut BTreeMap<String, String>) {
    let mut chars = text.chars().peekable();
    let read_string = |chars: &mut std::iter::Peekable<std::str::Chars>| -> Option<String> {
        while let Some(&c) = chars.peek() {
            if c == '"' {
                break;
            }
            if c == '}' {
                return None;
            }
            chars.next();
        }
        chars.next()?;
        let mut out = String::new();
        let mut pending_high: Option<u32> = None;
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let code: String = (0..4).filter_map(|_| chars.next()).collect();
                        let unit = u32::from_str_radix(&code, 16).ok()?;
                        if (0xD800..0xDC00).contains(&unit) {
                            pending_high = Some(unit);
                        } else if let (Some(high), true) = (pending_high.take(), (0xDC00..0xE000).contains(&unit)) {
                            out.extend(char::from_u32(0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00)));
                        } else {
                            out.extend(char::from_u32(unit));
                        }
                    }
                    other => out.push(other),
                },
                _ => out.push(c),
            }
        }
        None
    };
    while let Some(key) = read_string(&mut chars) {
        let Some(value) = read_string(&mut chars) else { break };
        map.entry(key.to_ascii_lowercase()).or_insert(value);
    }
}

/// Valeur d'un champ JSON (`"clé": "texte"` ou `"clé": nombre`) hors des objets `tags`.
fn json_field(text: &str, key: &str) -> Option<String> {
    let mut rest = text;
    let pattern = format!("\"{key}\":");
    while let Some(start) = rest.find(&pattern) {
        let value = rest[start + pattern.len()..].trim_start();
        let found = match value.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().map(str::to_string),
            None => value.split([',', '\n', '}']).next().map(|number| number.trim().to_string()),
        };
        if let Some(found) = found.filter(|found| !found.is_empty()) {
            return Some(found);
        }
        rest = &rest[start + pattern.len()..];
    }
    None
}

struct Reference {
    tags: BTreeMap<String, String>,
    sample_rate: Option<u32>,
    channels: Option<u16>,
    bits: Option<u8>,
    duration: Option<f64>,
}

fn ffprobe_reference(ffprobe: &Path, path: &Path) -> Result<Reference, String> {
    let output = Command::new(ffprobe)
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries"])
        .arg("stream_tags:format_tags:stream=sample_rate,channels,bits_per_raw_sample,bits_per_sample:format=duration")
        .args(["-of", "json"])
        .arg(path)
        .output()
        .map_err(|error| format!("lancement : {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).lines().next().unwrap_or("échec").to_string());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let number = |key: &str| json_field(&text, key).and_then(|value| value.parse::<f64>().ok());
    let bits = [number("bits_per_raw_sample"), number("bits_per_sample")].into_iter().flatten().find(|&bits| bits > 0.0);
    Ok(Reference {
        tags: parse_tags_json(&text),
        sample_rate: number("sample_rate").map(|rate| rate as u32),
        channels: number("channels").map(|channels| channels as u16),
        bits: bits.map(|bits| bits as u8),
        duration: number("duration"),
    })
}

/// Titre lu par ffprobe (`None` si ffprobe échoue ou n'en lit pas).
pub(super) fn ffprobe_title(ffprobe: &Path, path: &Path) -> Option<String> {
    ffprobe_reference(ffprobe, path).ok()?.tags.get("title").cloned()
}

/// Écarts de propriétés : (champ, nôtre, référence).
fn property_mismatches(ours: &AudioProperties, reference: &Reference) -> Vec<(&'static str, String, String)> {
    let mut found = Vec::new();
    let dsd = ours.sample_format == SampleFormat::Dsd;
    let rate = if dsd { ours.sample_rate / 8 } else { ours.sample_rate };
    if let Some(theirs) = reference.sample_rate.filter(|&theirs| theirs != rate) {
        found.push(("rate", rate.to_string(), theirs.to_string()));
    }
    if let Some(theirs) = reference.channels.filter(|&theirs| theirs != ours.channels) {
        found.push(("channels", ours.channels.to_string(), theirs.to_string()));
    }
    if let (Some(bits), Some(theirs)) = (ours.bits_per_sample(), reference.bits)
        && bits != theirs
    {
        found.push(("bits", bits.to_string(), theirs.to_string()));
    }
    let duration = ours.duration().map(|duration| duration.as_secs_f64()).filter(|_| ours.format != AudioFileFormat::Dsf);
    match (duration, reference.duration) {
        (Some(ours_seconds), Some(theirs)) => {
            let tolerance = if ours.frames_estimated { theirs * 0.01 } else { (theirs * 0.002).max(0.05) };
            if (ours_seconds - theirs).abs() > tolerance {
                found.push(("duration", format!("{ours_seconds:.3}"), format!("{theirs:.3}")));
            }
        }
        (None, Some(theirs)) if ours.format != AudioFileFormat::Dsf => found.push(("duration", "—".to_string(), format!("{theirs:.3}"))),
        _ => {}
    }
    found
}

/// Nos valeurs d'un champ, sous la forme qu'ffprobe donne.
fn ours(tags: &Tags, field: &str) -> Vec<String> {
    let all = |key: TagKey| tags.get_all(&key).to_vec();
    match field {
        "title" => all(TagKey::Title),
        "artist" => all(TagKey::Artist),
        "album" => all(TagKey::Album),
        "album_artist" => all(TagKey::AlbumArtist),
        "composer" => all(TagKey::Composer),
        "genre" => all(TagKey::Genre),
        "year" => tags.year().map(|year| vec![year.to_string()]).unwrap_or_default(),
        "track" => tags.track_number().map(|number| vec![number.to_string()]).unwrap_or_default(),
        "disc" => tags.disc_number().map(|number| vec![number.to_string()]).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Valeur d'ffprobe d'un champ (noms des différents formats).
fn theirs(map: &BTreeMap<String, String>, field: &str) -> Option<String> {
    let get = |names: &[&str]| names.iter().find_map(|name| map.get(*name).cloned());
    // Un numéro nul (« 0 », « 0/0 ») vaut absence.
    let number = |text: String| text.trim().chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u32>().ok().filter(|&n| n > 0).map(|n| n.to_string());
    match field {
        "album_artist" => get(&["album_artist", "albumartist", "album artist"]),
        // Années lisibles seulement (FFmpeg recopie aussi « 19__ » ou « 23/0 »).
        "year" => get(&["year", "date", "tdrc", "tyer", "wm/year"])
            .and_then(|date| date.trim().get(..4).map(str::to_string))
            .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit())),
        "track" => get(&["track", "tracknumber"]).and_then(number),
        "disc" => get(&["disc", "discnumber"]).and_then(number),
        _ => get(&[field]),
    }
}

#[derive(Default)]
struct Group {
    files: usize,
    identical_files: usize,
    errors: usize,
    mismatches: BTreeMap<&'static str, usize>,
    /// Champs que nous lisons et qu'ffprobe ne donne pas.
    extras: BTreeMap<&'static str, usize>,
    ours_time: Duration,
}

pub fn compare_tags_with_ffprobe(directory: impl AsRef<Path>, options: &TagComparisonOptions) -> io::Result<()> {
    let ffprobe = options.ffprobe.clone().unwrap_or_else(|| PathBuf::from("ffprobe"));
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
    let total: usize = by_extension.values().map(|paths| options.per_group.map_or(paths.len(), |limit| paths.len().min(limit))).sum();
    let mut done = 0;
    for (extension, paths) in &by_extension {
        // Échantillon réparti sur tout le dossier.
        let count = options.per_group.map_or(paths.len(), |limit| paths.len().min(limit));
        let step = (paths.len() as f64 / count.max(1) as f64).max(1.0);
        for index in 0..count {
            let path = &paths[((index as f64) * step) as usize];
            done += 1;
            eprint!("\r[{done}/{total}] {extension:<6}");
            let group = groups.entry(extension.clone()).or_default();
            group.files += 1;
            let started = Instant::now();
            let metadata = read_metadata(path);
            group.ours_time += started.elapsed();
            let (metadata, reference) = match (metadata, ffprobe_reference(&ffprobe, path)) {
                (Ok(metadata), Ok(reference)) => (metadata, reference),
                (ours, theirs) => {
                    group.errors += 1;
                    let _ = writeln!(log, "erreur | {} | maison {:?} | ffprobe {:?}", path.display(), ours.err(), theirs.err());
                    continue;
                }
            };
            let mut identical = true;
            for (field, ours, theirs) in property_mismatches(&metadata.properties, &reference) {
                identical = false;
                *group.mismatches.entry(field).or_default() += 1;
                let _ = writeln!(log, "différent | {field} | {} | maison {ours} | ffprobe {theirs}", path.display());
            }
            let tags = &metadata.tags;
            for field in FIELDS {
                let ours = ours(tags, field);
                let theirs = theirs(&reference.tags, field);
                if theirs.is_none() && !ours.is_empty() {
                    *group.extras.entry(field).or_default() += 1;
                    let _ = writeln!(log, "en plus | {field} | {} | maison {ours:?}", path.display());
                    continue;
                }
                let same = match &theirs {
                    None => ours.is_empty(),
                    Some(value) => {
                        let value = value.trim();
                        ours.iter().any(|ours| ours.trim() == value) || ours.join(";") == value || ours.join("; ") == value || ours.join(" / ") == value
                    }
                };
                if !same {
                    identical = false;
                    *group.mismatches.entry(field).or_default() += 1;
                    let _ = writeln!(log, "différent | {field} | {} | maison {ours:?} | ffprobe {theirs:?}", path.display());
                }
            }
            if identical {
                group.identical_files += 1;
            }
        }
    }
    eprintln!();
    let mut report = String::from("# Comparaison des tags maison / ffprobe\n\n");
    for (extension, group) in &groups {
        let _ = writeln!(
            report,
            "{extension} : {} fichiers, {} sans écart, {} erreurs, écarts {:?}, en plus {:?}, maison {:.2?} au total",
            group.files, group.identical_files, group.errors, group.mismatches, group.extras, group.ours_time
        );
    }
    print!("{report}");
    fs::create_dir_all("logs")?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_secs());
    let path = format!("logs/tags-ffprobe-{stamp}.log");
    fs::write(&path, format!("{report}\n## Détail\n\n{log}"))?;
    println!("Rapport : {path}");
    Ok(())
}
