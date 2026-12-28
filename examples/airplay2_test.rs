//! Essai d'AirPlay 2 sur un vrai appareil : recherche, association, puis quelques notes
//! douces. Dit à quelle étape ça échoue, sans jamais écrire ni clé ni code.
//!
//! `cargo run --release --example airplay2_test` : choisir l'appareil dans la liste.
//! `… -- <adresse IP>[:port]` : sans recherche. `… -- --forget` : oublie les associations gardées.

use karbon_audio::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use karbon_audio::output::OutputOptions;
use karbon_audio::output::airplay::{Airplay2Access, Airplay2Device, Airplay2Step, AirplayCredentials, AirplayEndpoint, AirplayFailure, AirplayOptions, AirplayPairing, AirplayTarget, discover_airplay_endpoints};
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

const SENDER: &str = "karbon-audio (essai)";
const RATE: u32 = 44_100;
/// Environ -26 dB sous le maximum : audible sans surprendre.
const LEVEL: f32 = 0.05;
const NOTES: [f32; 8] = [261.63, 293.66, 329.63, 349.23, 392.0, 440.0, 493.88, 523.25];

fn main() {
    println!("Essai AirPlay 2 de karbon-audio {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
    let argument = std::env::args().nth(1);
    if argument.as_deref() == Some("--forget") {
        let _ = std::fs::remove_file(keys_file());
        println!("Associations gardées ici : oubliées.");
        return;
    }
    println!("Télé et appareil allumés, sur l'écran d'accueil : une Apple TV qui sort de veille coupe le son une vingtaine de secondes.");
    let outcome = find(argument.as_deref()).and_then(|device| try_device(&device));
    match outcome {
        Ok(()) => println!("\nRÉSULTAT : toutes les étapes sont passées."),
        Err(message) => println!("\nRÉSULTAT : ÉCHEC, {message}"),
    }
    println!("Cette sortie peut être copiée telle quelle : elle ne contient ni clé ni code.");
}

// ----- Étape 1 : recherche -----

fn find(address: Option<&str>) -> Result<Airplay2Device, String> {
    if let Some(address) = address {
        let (ip, port) = match (address.parse::<Ipv4Addr>(), address.parse::<SocketAddr>()) {
            (Ok(ip), _) => (ip, 7000),
            (_, Ok(SocketAddr::V4(address))) => (*address.ip(), address.port()),
            _ => return Err(format!("« {address} » n'est pas une adresse IPv4")),
        };
        println!("[1/5 RECHERCHE] sautée : adresse donnée, port {port}");
        return Ok(Airplay2Device::at("appareil donné par son adresse", ip, port));
    }
    println!("[1/5 RECHERCHE] pendant 4 secondes...");
    let options = AirplayOptions { airplay2: true, ..AirplayOptions::default() };
    let endpoints = discover_airplay_endpoints(Duration::from_secs(4), &interfaces(), &options).map_err(|error| format!("à la RECHERCHE : {error}"))?;
    let mut devices = Vec::new();
    for AirplayEndpoint { airplay1, airplay2, name, model, .. } in endpoints {
        let Some(device) = airplay2 else {
            println!("      {name} ({model}) : AirPlay 1 seulement");
            continue;
        };
        let access = match device.access() {
            Airplay2Access::Open => "sans code",
            Airplay2Access::Code => "code à la première connexion",
            Airplay2Access::Password => "mot de passe",
        };
        println!("  {:2}. {name} ({model}, version {}, {access}{}{})", devices.len() + 1, device.version, if airplay1.is_some() { ", aussi AirPlay 1" } else { "" }, if device.supports_ptp() { ", PTP" } else { "" });
        devices.push(device);
    }
    if devices.is_empty() {
        return Err("à la RECHERCHE : aucun appareil AirPlay 2 trouvé. Même réseau ? Pare-feu ? Sinon, donner son adresse IP".into());
    }
    let choice = ask("Numéro de l'appareil : ").parse::<usize>().ok().and_then(|number| number.checked_sub(1));
    choice.filter(|&index| index < devices.len()).map(|index| devices.swap_remove(index)).ok_or_else(|| "numéro inconnu".into())
}

/// Adresses de ce PC : la recherche part de chaque carte réseau. Vide : la carte par défaut.
fn interfaces() -> Vec<Ipv4Addr> {
    let Ok(name) = std::env::var("COMPUTERNAME") else { return Vec::new() };
    let addresses = (name.as_str(), 0).to_socket_addrs().into_iter().flatten();
    addresses.filter_map(|address| if let SocketAddr::V4(address) = address { Some(*address.ip()) } else { None }).filter(|ip| !ip.is_loopback()).collect()
}

// ----- Étapes 2 à 5 -----

fn try_device(device: &Airplay2Device) -> Result<(), String> {
    let kept = kept_keys(device);
    if kept.is_some() {
        println!("[2/5 ASSOCIATION] déjà faite : clés relues");
    }
    let result = play(device, kept);
    let result = match result {
        // Clés absentes, ou oubliées par l'appareil.
        Err((AirplayFailure::PairingRequired, _)) => {
            let credentials = pair(device).map_err(|error| format!("à l'ASSOCIATION : {error}"))?;
            play(device, Some(credentials))
        }
        other => other,
    };
    result.map_err(|(_, message)| message)
}

fn pair(device: &Airplay2Device) -> io::Result<AirplayCredentials> {
    println!("[2/5 ASSOCIATION] l'appareil demande un code...");
    let pairing = AirplayPairing::start(device)?;
    println!("      Un code doit s'afficher sur l'appareil.");
    let code = ask_hidden("      Le taper ici (il reste invisible) puis Entrée : ");
    let credentials = pairing.finish(&code, SENDER)?;
    println!("[2/5 ASSOCIATION] réussie");
    if let Err(error) = keep_keys(device, &credentials) {
        println!("      Clés non gardées ({error}) : le code sera redemandé.");
    }
    Ok(credentials)
}

fn play(device: &Airplay2Device, credentials: Option<AirplayCredentials>) -> Result<(), (AirplayFailure, String)> {
    let options = AirplayOptions { airplay2: true, credentials, sender_name: SENDER.into() };
    let target = AirplayTarget::with_options(&device.clone().into(), &options);
    let result = play_notes(&target);
    let report = target.airplay2_report();
    let failure = target.failure();
    target.close();
    let Some(report) = report else { return result.map_err(|error| (AirplayFailure::Refused, error.to_string())) };
    println!("--- déroulé ---");
    report.log.iter().for_each(|line| println!("  {line}"));
    println!("--- horloge demandée {} fois, {} paquets envoyés, {} renvoyés ---", report.clock_requests, report.packets_sent, report.packets_resent);
    let step = match report.step {
        Airplay2Step::Connection => "à la CONNEXION",
        Airplay2Step::Pairing => "à l'ASSOCIATION",
        Airplay2Step::Setup => "au SETUP",
        Airplay2Step::Clock => "à l'HORLOGE",
        Airplay2Step::Sound => "au SON",
    };
    if let Err(error) = result {
        return Err((failure.unwrap_or(AirplayFailure::Lost), format!("{step} : {error}")));
    }
    if report.clock_requests == 0 {
        return Err((AirplayFailure::ClockRefused, "à l'HORLOGE : l'appareil n'a jamais demandé l'heure (pare-feu de ce PC, ou horloge PTP exigée)".into()));
    }
    if !ask("As-tu entendu une gamme de huit notes ? (o/n) ").to_lowercase().starts_with('o') {
        return Err((AirplayFailure::Refused, "au SON : tout est accepté, mais rien n'est entendu".into()));
    }
    Ok(())
}

/// Une gamme : huit notes d'une seconde.
fn play_notes(target: &AirplayTarget) -> io::Result<()> {
    let spec = AudioSpec { sample_rate: RATE, channels: 2, format: SampleFormat::Float };
    let mut output = target.open(spec, &OutputOptions::default())?;
    println!("[3/5 SETUP] accepté");
    println!("[4/5 HORLOGE] et [5/5 SON] : huit notes douces, 2 secondes après le départ...");
    for (index, note) in NOTES.iter().enumerate() {
        let frames = RATE as usize;
        let wave: Vec<f32> = (0..frames)
            .map(|frame| {
                // Montée et descente de 20 ms : pas de claquement entre deux notes.
                let envelope = (frame.min(frames - frame) as f32 / 882.0).min(1.0);
                (frame as f32 / RATE as f32 * note * std::f32::consts::TAU).sin() * LEVEL * envelope
            })
            .collect();
        let planes = [wave.clone(), wave];
        let block = AudioBlock { spec, frames, planes: AudioPlanes::Float(&planes) };
        let mut done = 0;
        while done < frames {
            done += output.write(&block, done)?;
        }
        let clock = target.airplay2_report().map_or(0, |report| report.clock_requests);
        println!("      note {} partie, horloge demandée {clock} fois", index + 1);
    }
    output.drain()?;
    output.close()
}

// ----- Clés gardées, hors du dépôt -----

fn keys_file() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    home.join(".karbon-airplay2-essai")
}

/// Lignes « adresse IP, clés » : le nom affiché change selon la façon de trouver l'appareil.
fn kept_keys(device: &Airplay2Device) -> Option<AirplayCredentials> {
    let text = std::fs::read_to_string(keys_file()).ok()?;
    let ip = device.ip.to_string();
    text.lines().filter_map(|line| line.split_once('\t')).filter(|(address, _)| *address == ip).find_map(|(_, keys)| AirplayCredentials::import(keys))
}

fn keep_keys(device: &Airplay2Device, credentials: &AirplayCredentials) -> io::Result<()> {
    let ip = device.ip.to_string();
    let others = std::fs::read_to_string(keys_file()).unwrap_or_default();
    let mut text: String = others.lines().filter(|line| line.split('\t').next() != Some(&ip)).map(|line| format!("{line}\n")).collect();
    text.push_str(&format!("{ip}\t{}\n", credentials.export()));
    std::fs::write(keys_file(), text)
}

// ----- Clavier -----

fn ask(question: &str) -> String {
    print!("{question}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    line.trim().to_string()
}

/// Le code ne s'affiche pas : la sortie peut être copiée sans lui.
fn ask_hidden(question: &str) -> String {
    set_echo(false);
    let answer = ask(question);
    set_echo(true);
    println!();
    answer
}

#[cfg(windows)]
fn set_echo(enabled: bool) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(kind: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(console: *mut std::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: *mut std::ffi::c_void, mode: u32) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const ENABLE_ECHO_INPUT: u32 = 4;
    let mut mode = 0;
    // SAFETY : la poignée de l'entrée vit autant que le programme ; `mode` est écrit sur place.
    unsafe {
        let console = GetStdHandle(STD_INPUT_HANDLE);
        if GetConsoleMode(console, &mut mode) != 0 {
            SetConsoleMode(console, if enabled { mode | ENABLE_ECHO_INPUT } else { mode & !ENABLE_ECHO_INPUT });
        }
    }
}

#[cfg(not(windows))]
fn set_echo(enabled: bool) {
    let _ = std::process::Command::new("stty").arg(if enabled { "echo" } else { "-echo" }).status();
}
