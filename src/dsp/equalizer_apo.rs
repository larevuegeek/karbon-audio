//! Format texte d'Equalizer APO, celui des corrections de casques AutoEQ
//! (« ParametricEQ.txt ») :
//!
//! ```text
//! Preamp: -6.2 dB
//! Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70
//! Filter 2: ON PK Fc 2900 Hz Gain -3.1 dB Q 1.90
//! Channel: L
//! Filter 3: ON PK Fc 6000 Hz Gain 2 dB BW Oct 0.5
//! ```
//!
//! Lu : `Preamp`, `Channel` (L, R, C, LFE, RL, RR, SL, SR, numéros à partir de 1, `all`),
//! `Filter` de types PK/PEQ/Modal, LP/LPQ, HP/HPQ, BP, LS/LSC, HS/HSC (Q, pente « x dB » ou
//! pente par défaut), NO, AP ; Q ou largeur `BW Oct`. Les lignes non prises en charge
//! (IIR, `LS 6dB`, `Delay`, `Convolution`, `GraphicEQ`…) sont rendues à part, avec leur
//! numéro, plutôt qu'interprétées de travers.
//!
//! Choix là où la référence d'Equalizer APO ne dit rien : un Q absent vaut 0,707 (LP, HP,
//! BP, NO) ; un plateau sans Q ni pente prend la pente 0,9 (10,8 dB/octave) ; un préampli
//! sous un `Channel` limité devient une bande de gain plat sur ces canaux.

use super::biquad::EqFilter;
use super::equalizer::Equalizer;
use super::equalizer_settings::{DEFAULT_Q, EqBand, EqualizerSettings};
use std::fmt::Write as _;

/// Résultat d'un import.
#[derive(Debug, Clone, PartialEq)]
pub struct ApoImport {
    pub settings: EqualizerSettings,
    /// Lignes ignorées : (numéro à partir de 1, texte, raison).
    pub ignored: Vec<(usize, String, String)>,
}

/// Pente des plateaux sans Q.
const DEFAULT_SHELF_SLOPE: f64 = 0.9;

/// Noms de canaux, dans l'ordre WAVE.
const CHANNEL_NAMES: [(&str, u8); 9] = [("L", 0), ("R", 1), ("C", 2), ("LFE", 3), ("SUB", 3), ("RL", 4), ("RR", 5), ("SL", 6), ("SR", 7)];

/// Lit un texte Equalizer APO. Le préampli automatique est désactivé : le fichier porte le
/// sien (AutoEQ le calcule pour éviter l'écrêtage).
pub fn parse_equalizer_apo(text: &str) -> ApoImport {
    let mut settings = EqualizerSettings { auto_preamp: false, ..EqualizerSettings::default() };
    let mut ignored = Vec::new();
    let mut channels: Vec<u8> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut ignore = |reason: &str| ignored.push((index + 1, raw.trim().to_string(), reason.to_string()));
        let Some((command, parameters)) = line.split_once(':') else {
            ignore("ligne sans commande");
            continue;
        };
        let command = command.trim().to_ascii_lowercase();
        let tokens: Vec<&str> = parameters.split_whitespace().collect();
        if command == "preamp" {
            match tokens.first().and_then(|token| parse_number(token)) {
                Some(db) if channels.is_empty() => settings.preamp_db += db as f32,
                Some(db) => settings.bands.push(EqBand::gain(db as f32).on_channels(&channels)),
                None => ignore("préampli illisible"),
            }
        } else if command == "channel" {
            match parse_channels(&tokens) {
                Some(selection) => channels = selection,
                None => ignore("canal inconnu"),
            }
        } else if command == "filter" || command.starts_with("filter ") {
            match parse_filter(&tokens) {
                Ok(mut band) => {
                    band.channels = channels.clone();
                    settings.bands.push(band);
                }
                Err(reason) => ignore(reason),
            }
        } else {
            ignore("commande non prise en charge");
        }
    }
    ApoImport { settings, ignored }
}

fn parse_number(token: &str) -> Option<f64> {
    token.trim().parse::<f64>().ok().filter(|value| value.is_finite())
}

fn parse_channels(tokens: &[&str]) -> Option<Vec<u8>> {
    let mut selection = Vec::new();
    for token in tokens {
        let upper = token.to_ascii_uppercase();
        if upper == "ALL" {
            return Some(Vec::new());
        }
        let index = match upper.parse::<u8>() {
            Ok(number) if number >= 1 => number - 1,
            Ok(_) => return None,
            Err(_) => CHANNEL_NAMES.iter().find(|(name, _)| *name == upper).map(|&(_, index)| index)?,
        };
        if !selection.contains(&index) {
            selection.push(index);
        }
    }
    (!selection.is_empty()).then_some(selection)
}

fn parse_filter(tokens: &[&str]) -> Result<EqBand, &'static str> {
    let mut rest = tokens.iter().map(|token| token.trim()).peekable();
    let enabled = match rest.next().map(str::to_ascii_uppercase).as_deref() {
        Some("ON") => true,
        Some("OFF") => false,
        _ => return Err("état ON/OFF attendu"),
    };
    let kind = rest.next().map(str::to_ascii_uppercase).ok_or("type de filtre attendu")?;
    let filter = match kind.as_str() {
        "PK" | "PEQ" | "MODAL" => EqFilter::Peak,
        "LP" | "LPQ" => EqFilter::LowPass,
        "HP" | "HPQ" => EqFilter::HighPass,
        "BP" => EqFilter::BandPass,
        "LS" | "LSC" => EqFilter::LowShelf,
        "HS" | "HSC" => EqFilter::HighShelf,
        "NO" => EqFilter::Notch,
        "AP" => EqFilter::AllPass,
        "IIR" => return Err("filtre IIR libre non pris en charge"),
        _ => return Err("type de filtre inconnu"),
    };
    let shelf = matches!(filter, EqFilter::LowShelf | EqFilter::HighShelf);
    // Pente d'un plateau : « LSC 12 dB Fc … » ; « LS 6dB » / « LS 12dB » (fréquence de
    // coupure, autre définition) ne sont pas pris en charge.
    let mut slope_db = None;
    if shelf && let Some(next) = rest.peek().copied() {
        let lower = next.to_ascii_lowercase();
        if let Some(number) = lower.strip_suffix("db").and_then(parse_number) {
            slope_db = Some(number);
            rest.next();
        } else if let Some(number) = parse_number(next) {
            rest.next();
            if rest.peek().is_some_and(|unit| unit.eq_ignore_ascii_case("db")) {
                rest.next();
            }
            slope_db = Some(number);
        }
        if (kind == "LS" || kind == "HS") && slope_db.is_some() {
            return Err("plateau à pente fixe et fréquence de coupure (LS/HS 6dB, 12dB) non pris en charge");
        }
    }
    let (mut frequency, mut gain, mut q, mut bandwidth) = (None, None, None, None);
    while let Some(key) = rest.next() {
        match key.to_ascii_lowercase().as_str() {
            "fc" => frequency = rest.next().and_then(parse_number),
            "gain" => gain = rest.next().and_then(parse_number),
            "q" => q = rest.next().and_then(parse_number),
            "bw" => {
                if rest.peek().is_some_and(|unit| unit.eq_ignore_ascii_case("oct")) {
                    rest.next();
                }
                bandwidth = rest.next().and_then(parse_number);
            }
            // Unités, et le « T60 target … ms » d'un filtre Modal.
            _ => {}
        }
    }
    let frequency = frequency.filter(|value| *value > 0.0).ok_or("fréquence (Fc) attendue")?;
    let gain = if filter.uses_gain() { gain.ok_or("gain attendu")? } else { 0.0 };
    let q = match (q, bandwidth) {
        (Some(q), _) => q,
        (None, Some(octaves)) => {
            let ratio = 2f64.powf(octaves);
            ratio.sqrt() / (ratio - 1.0)
        }
        (None, None) if shelf => shelf_q(gain, slope_db.map_or(DEFAULT_SHELF_SLOPE, |db| db / 12.0)),
        (None, None) if matches!(filter, EqFilter::Peak | EqFilter::AllPass) => return Err("Q ou BW attendu"),
        (None, None) => f64::from(DEFAULT_Q),
    };
    if !(q.is_finite() && q > 0.0) {
        return Err("Q invalide");
    }
    Ok(EqBand { enabled, ..EqBand::new(filter, frequency as f32, gain as f32, q as f32) })
}

/// Q équivalent à une pente S de plateau (Audio EQ Cookbook).
fn shelf_q(gain_db: f64, slope: f64) -> f64 {
    let a = 10f64.powf(gain_db / 40.0);
    1.0 / ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).max(1e-9).sqrt()
}

/// Écrit les réglages au format Equalizer APO. Le préampli écrit est celui appliqué
/// (automatique compris, calculé à 48 kHz) : le fichier se suffit à lui-même.
pub fn to_equalizer_apo(settings: &EqualizerSettings) -> String {
    let channels = settings.referenced_channels().max(2);
    let preamp = Equalizer::new(settings, 48_000, channels).preamp_db();
    let mut text = String::new();
    let _ = writeln!(text, "Preamp: {} dB", round(preamp));
    // Groupes par canaux visés, dans l'ordre d'apparition (des filtres en série commutent).
    let mut groups: Vec<&[u8]> = Vec::new();
    for band in &settings.bands {
        if !groups.contains(&band.channels.as_slice()) {
            groups.push(&band.channels);
        }
    }
    groups.sort_by_key(|group| !group.is_empty());
    let mut number = 0;
    for group in groups {
        if group.is_empty() {
            if text.lines().count() > 1 {
                let _ = writeln!(text, "Channel: all");
            }
        } else {
            let names: Vec<String> = group.iter().map(|&index| channel_name(index)).collect();
            let _ = writeln!(text, "Channel: {}", names.join(" "));
        }
        for band in settings.bands.iter().filter(|band| band.channels.as_slice() == group) {
            if band.filter == EqFilter::Gain {
                let _ = writeln!(text, "Preamp: {} dB", round(f64::from(band.gain_db)));
                continue;
            }
            number += 1;
            let state = if band.enabled { "ON" } else { "OFF" };
            let (code, gain) = match band.filter {
                EqFilter::Peak => ("PK", true),
                EqFilter::LowShelf => ("LSC", true),
                EqFilter::HighShelf => ("HSC", true),
                EqFilter::LowPass => ("LPQ", false),
                EqFilter::HighPass => ("HPQ", false),
                EqFilter::BandPass => ("BP", false),
                EqFilter::Notch => ("NO", false),
                EqFilter::AllPass => ("AP", false),
                EqFilter::Gain => unreachable!(),
            };
            let _ = write!(text, "Filter {number}: {state} {code} Fc {} Hz", round(f64::from(band.frequency)));
            if gain {
                let _ = write!(text, " Gain {} dB", round(f64::from(band.gain_db)));
            }
            let _ = writeln!(text, " Q {}", round(f64::from(band.q)));
        }
    }
    text
}

fn channel_name(index: u8) -> String {
    match index {
        0 => "L".into(),
        1 => "R".into(),
        _ => (u16::from(index) + 1).to_string(),
    }
}

/// Nombre court et relisible (4 décimales au plus).
fn round(value: f64) -> String {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    format!("{rounded}")
}
