//! Commandes de diagnostic de la lecture locale :
//! `--list-devices`
//! `--play <fichier> [--device <id>] [--exclusive] [--seconds N] [--seek S] [--buffer-ms N]
//!         [--pause-at S] [--then <fichier>]…` (`--pause-at` : pause d'une seconde à S s de lecture)
//!         [--buffer S] [--preload-mb N] [--volume 0..1] [--rate Hz]
//!         [--resample fast|high|veryhigh] [--replaygain track|album|smart] [--preamp dB]
//!         [--crossfade S] [--no-anti-pop] [--eq <préréglage|fichier Equalizer APO>]
//!         [--cue mm:ss:ff,mm:ss:ff…] (`--cue` : le fichier découpé en pistes enchaînées à ces débuts)
//!         [--next-at S] [--seek-at S:T] (piste suivante, ou déplacement à T s, après S s de lecture)
//!         [--track stereo/N|multichannel/N] (piste d'une image SACD)
//!         [--multichannel-dsd pcm|dsd] (DSD multicanal sur un DAC stéréo : PCM ou DSD stéréo recodé)
//!         [--dsd-output native|pcm] (DSD natif/DoP, ou toujours converti en PCM)
//! Affiche le format matériel retenu, la position, et mesure le rythme de l'horloge du
//! périphérique contre l'horloge murale (une dérive nette trahit un tampon mal alimenté).

use karbon_audio::decoder::{TrackId, TrackRange};
use karbon_audio::dsp::{EqPreset, EqualizerSettings, parse_equalizer_apo};
use karbon_audio::output::{DeviceCapabilities, device_capabilities, list_output_details, output_backend_name};
use karbon_audio::player::{AudioPlayer, CrossfadeSettings, DsdOutput, MultichannelDsd, PlaybackChain, PlaybackState, PlayerEvent, PlayerOptions, ReplayGainMode};
use karbon_audio::resampler::ResamplerQuality;
use karbon_audio::library::TrackRef;
use karbon_audio::tags::TagKey;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Exécute la commande si les arguments la concernent ; `Ok(false)` sinon.
pub fn run_player_cli(args: &[String]) -> io::Result<bool> {
    match args.first().map(String::as_str) {
        Some("--list-devices") => {
            list_devices()?;
            Ok(true)
        }
        Some("--play") => {
            play(&args[1..])?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn list_devices() -> io::Result<()> {
    let devices = list_output_details()?;
    if devices.is_empty() {
        println!("Aucune sortie audio locale ({}).", output_backend_name());
        return Ok(());
    }
    println!("Sorties audio ({}) :", output_backend_name());
    for (index, device) in devices.iter().enumerate() {
        let marker = if device.is_default { " (défaut)" } else { "" };
        println!("  {:>2}. {}{marker}\n      id : {}", index + 1, device.name, device.id);
        let mut facts = Vec::new();
        if let Some(manufacturer) = &device.manufacturer {
            facts.push(format!("fabricant {manufacturer}"));
        }
        if let Some(adapter) = &device.adapter {
            facts.push(format!("adaptateur {adapter}"));
        }
        if let Some(bus) = device.bus {
            facts.push(format!("liaison {bus:?}"));
        }
        if let Some(channels) = device.max_channels {
            facts.push(format!("{channels} canaux"));
        }
        match &device.direct_id {
            Some(direct) if *direct != device.id => facts.push(format!("accès direct {direct}")),
            Some(_) => {}
            None => facts.push("pas d'accès direct".into()),
        }
        if !facts.is_empty() {
            println!("      {}", facts.join(" ; "));
        }
        match device_capabilities(Some(&device.id)) {
            Ok(capabilities) => println!("      {}", describe_capabilities(&capabilities)),
            Err(error) => println!("      capacités inconnues : {error}"),
        }
    }
    Ok(())
}

fn describe_capabilities(capabilities: &DeviceCapabilities) -> String {
    let mut parts = Vec::new();
    match (capabilities.exclusive_rates.first(), capabilities.exclusive_rates.last()) {
        (Some(low), Some(high)) => {
            let mut bits: Vec<String> = capabilities.exclusive_bits.iter().map(u8::to_string).collect();
            if capabilities.exclusive_float {
                bits.push("flottant".into());
            }
            parts.push(format!("exclusif {}–{} kHz, {} bits", f64::from(*low) / 1000.0, f64::from(*high) / 1000.0, bits.join("/")));
        }
        _ => parts.push("exclusif : aucun format".into()),
    }
    if !capabilities.dop_rates.is_empty() {
        let dsd: Vec<String> = capabilities.dop_rates.iter().map(|rate| format!("DSD{}", rate / 44_100)).collect();
        parts.push(format!("DoP {}", dsd.join("/")));
    }
    if let (Some(rate), Some(bits), Some(channels)) = (capabilities.mix_rate, capabilities.mix_bits, capabilities.mix_channels) {
        parts.push(format!("mixeur {rate} Hz {bits} bits {channels} canaux"));
    }
    parts.join(" ; ")
}

struct PlayArguments {
    file: PathBuf,
    then: Vec<PathBuf>,
    /// Débuts des pistes CUE dans `file`, en trames de 1/75 s.
    cue: Vec<u64>,
    /// Piste d'une image SACD.
    track: Option<TrackId>,
    options: PlayerOptions,
    seconds: Option<f64>,
    seek: Option<f64>,
    pause_at: Option<f64>,
    next_at: Option<f64>,
    seek_at: Option<(f64, f64)>,
}

fn parse(args: &[String]) -> io::Result<PlayArguments> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    let mut rest = args.iter();
    let file = rest.next().ok_or_else(|| invalid("--play attend un fichier".into()))?;
    let mut parsed = PlayArguments {
        file: PathBuf::from(file),
        then: Vec::new(),
        cue: Vec::new(),
        track: None,
        options: PlayerOptions::default(),
        seconds: None,
        seek: None,
        pause_at: None,
        next_at: None,
        seek_at: None,
    };
    while let Some(arg) = rest.next() {
        let mut value = |name: &str| rest.next().cloned().ok_or_else(|| invalid(format!("{name} attend une valeur")));
        let number = |name: &str, text: String| text.parse::<f64>().map_err(|_| invalid(format!("{name} : nombre attendu")));
        match arg.as_str() {
            "--device" => parsed.options.output.device_id = Some(value("--device")?),
            "--exclusive" => parsed.options.output.exclusive = true,
            "--seconds" => parsed.seconds = Some(number("--seconds", value("--seconds")?)?),
            "--seek" => parsed.seek = Some(number("--seek", value("--seek")?)?),
            "--buffer-ms" => parsed.options.output.buffer_ms = number("--buffer-ms", value("--buffer-ms")?)? as u32,
            "--buffer" => parsed.options.buffer_seconds = number("--buffer", value("--buffer")?)? as f32,
            "--preload-mb" => parsed.options.preload_bytes = (number("--preload-mb", value("--preload-mb")?)? * 1_048_576.0) as u64,
            "--volume" => parsed.options.volume = number("--volume", value("--volume")?)? as f32,
            "--rate" => parsed.options.output_rate = Some(number("--rate", value("--rate")?)? as u32),
            "--preamp" => parsed.options.replay_gain.preamp_db = number("--preamp", value("--preamp")?)? as f32,
            "--crossfade" => {
                let seconds = number("--crossfade", value("--crossfade")?)?;
                parsed.options.crossfade = Some(CrossfadeSettings { duration_ms: (seconds * 1000.0) as u32, ..CrossfadeSettings::default() });
            }
            "--no-anti-pop" => parsed.options.anti_pop = false,
            "--eq" => parsed.options.equalizer = Some(equalizer(&value("--eq")?)?),
            "--resample" => {
                parsed.options.resampler_quality = match value("--resample")?.as_str() {
                    "fast" => ResamplerQuality::Fast,
                    "high" => ResamplerQuality::High,
                    "veryhigh" => ResamplerQuality::VeryHigh,
                    other => return Err(invalid(format!("--resample : fast, high ou veryhigh, pas {other}"))),
                }
            }
            "--replaygain" => {
                parsed.options.replay_gain.mode = match value("--replaygain")?.as_str() {
                    "off" => ReplayGainMode::Off,
                    "track" => ReplayGainMode::Track,
                    "album" => ReplayGainMode::Album,
                    "smart" => ReplayGainMode::Smart,
                    other => return Err(invalid(format!("--replaygain : off, track, album ou smart, pas {other}"))),
                }
            }
            "--pause-at" => parsed.pause_at = Some(number("--pause-at", value("--pause-at")?)?),
            "--next-at" => parsed.next_at = Some(number("--next-at", value("--next-at")?)?),
            "--seek-at" => {
                let text = value("--seek-at")?;
                let (at, to) = text.split_once(':').ok_or_else(|| invalid("--seek-at : S:T attendu".into()))?;
                parsed.seek_at = Some((number("--seek-at", at.into())?, number("--seek-at", to.into())?));
            }
            "--then" => parsed.then.push(PathBuf::from(value("--then")?)),
            "--cue" => parsed.cue = value("--cue")?.split(',').map(cue_time).collect::<io::Result<_>>()?,
            "--track" => {
                let text = value("--track")?;
                parsed.track = Some(text.parse().map_err(|_| invalid(format!("--track : stereo/N ou multichannel/N attendu, pas {text}")))?);
            }
            "--multichannel-dsd" => {
                parsed.options.multichannel_dsd = match value("--multichannel-dsd")?.as_str() {
                    "pcm" => MultichannelDsd::Pcm,
                    "dsd" => MultichannelDsd::StereoDsd,
                    other => return Err(invalid(format!("--multichannel-dsd : pcm ou dsd, pas {other}"))),
                }
            }
            "--dsd-output" => {
                parsed.options.dsd_output = match value("--dsd-output")?.as_str() {
                    "native" => DsdOutput::Native,
                    "pcm" => DsdOutput::Pcm,
                    other => return Err(invalid(format!("--dsd-output : native ou pcm, pas {other}"))),
                }
            }
            other => return Err(invalid(format!("Option inconnue : {other}"))),
        }
    }
    Ok(parsed)
}

/// Conversions subies par la piste ; `None` : aucune.
fn describe_chain(chain: &PlaybackChain) -> Option<String> {
    let mut parts = Vec::new();
    if chain.dsd_remodulated {
        parts.push(format!("{} canaux réduits en stéréo puis recodés en DSD", chain.decoded.channels));
    } else if chain.downmixed {
        parts.push(format!("{} canaux réduits en stéréo", chain.decoded.channels));
    }
    if let Some(rate) = chain.dsd_to_pcm {
        parts.push(format!("DSD converti en PCM {rate} Hz"));
    }
    if let Some(rate) = chain.resampled_from {
        parts.push(format!("rééchantillonné depuis {rate} Hz"));
    }
    if let Some(fallback) = chain.fallback {
        parts.push(format!("repli : {fallback:?}"));
    }
    (!parts.is_empty()).then(|| parts.join(" ; "))
}

/// `--eq` : un préréglage (`rock`, `bass_boost`…) ou un fichier Equalizer APO / AutoEQ.
fn equalizer(value: &str) -> io::Result<EqualizerSettings> {
    if let Ok(preset) = value.parse::<EqPreset>() {
        return Ok(EqualizerSettings::preset(preset));
    }
    let text = std::fs::read_to_string(value).map_err(|error| {
        let presets: Vec<&str> = EqPreset::ALL.iter().map(|preset| preset.name()).collect();
        io::Error::new(error.kind(), format!("--eq {value} : ni préréglage ({}) ni fichier lisible ({error})", presets.join(", ")))
    })?;
    let import = parse_equalizer_apo(&text);
    for (line, content, reason) in &import.ignored {
        eprintln!("  égaliseur : ligne {line} ignorée ({reason}) : {content}");
    }
    println!("Égaliseur : {} bandes, préampli {} dB", import.settings.bands.len(), import.settings.preamp_db);
    Ok(import.settings)
}

/// Échantillon (instant, trames jouées) pour mesurer le rythme de l'horloge matérielle.
type ClockSample = (Instant, u64);

/// `mm:ss:ff` d'une feuille CUE, en trames de 1/75 s.
fn cue_time(text: &str) -> io::Result<u64> {
    let parts: Vec<u64> = text.trim().split(':').map(str::parse).collect::<Result<_, _>>().map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("--cue : mm:ss:ff attendu, pas {text}")))?;
    match parts[..] {
        [minutes, seconds, frames] if seconds < 60 && frames < 75 => Ok((minutes * 60 + seconds) * 75 + frames),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("--cue : mm:ss:ff attendu, pas {text}"))),
    }
}

fn play(args: &[String]) -> io::Result<()> {
    let mut arguments = parse(args)?;
    let player = AudioPlayer::with_options(arguments.options.clone())?;
    if let Some(track) = arguments.track {
        player.play_all([TrackRef::new(&arguments.file, track)], 0)?;
    } else if arguments.cue.is_empty() {
        player.play(&arguments.file)?;
    } else {
        let tracks = arguments.cue.iter().enumerate().map(|(index, &start)| TrackRef::with_range(&arguments.file, TrackRange::new(start, arguments.cue.get(index + 1).copied())));
        player.play_all(tracks, 0)?;
    }
    if let Some(seek) = arguments.seek {
        player.seek(seek)?;
    }
    for next in &arguments.then {
        player.enqueue(next)?;
    }
    let started = Instant::now();
    let deadline = arguments.seconds.map(|seconds| started + Duration::from_secs_f64(seconds));
    let mut last_print = Instant::now();
    // Une seconde de chauffe : le démarrage du flux n'est pas une dérive.
    let mut warmup_until = started + Duration::from_secs(1);
    let mut first: Option<ClockSample> = None;
    let mut last: Option<ClockSample> = None;
    let mut rate = 0;
    let mut failure = None;
    let mut finished = false;
    // Pause de test : (début de la pause, horloge à ce moment).
    let mut pause: Option<(Instant, u64)> = None;
    while !finished {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
        if let Some(event) = player.next_event(Duration::from_millis(50)) {
            match event {
                PlayerEvent::TrackStarted { path, hardware, gapless, .. } => {
                    let how = if gapless { "enchaînée sans blanc" } else { "ouverte" };
                    println!("▶ {} ({how})\n  Format matériel : {hardware}", path.display());
                    if let Some(chain) = player.status().chain.as_ref().and_then(describe_chain) {
                        println!("  Conversions : {chain}");
                    }
                    if arguments.options.equalizer.is_some() {
                        // L'état est publié au premier bloc écrit.
                        std::thread::sleep(Duration::from_millis(100));
                        let active = player.status().equalizer_active;
                        println!("  Égaliseur : {}", if active { "actif" } else { "contourné (DSD ou réglages neutres)" });
                    }
                    rate = hardware.sample_rate;
                    // Périphérique rouvert : son horloge repart de zéro, la mesure aussi.
                    if !gapless {
                        first = None;
                        last = None;
                        warmup_until = Instant::now() + Duration::from_millis(500);
                    }
                }
                PlayerEvent::TrackEnded { path, .. } => println!("■ Fin de {}", path.display()),
                PlayerEvent::QueueFinished => finished = true,
                PlayerEvent::Error { path, message, .. } => {
                    let at = path.map(|path| format!("{} : ", path.display())).unwrap_or_default();
                    eprintln!("✖ {at}{message}");
                    failure = Some(message);
                    finished = true;
                }
                PlayerEvent::OutputLost { message } => eprintln!("⚠ Sortie perdue ({message}) : reprise"),
                PlayerEvent::BufferUnderrun { position_seconds, silence_seconds, .. } => {
                    eprintln!("⚠ {silence_seconds:.1} s de silence à {position_seconds:.1} s : la lecture n'a pas suivi")
                }
                PlayerEvent::TagsChanged { tags, .. } => {
                    let field = |key: TagKey| tags.get(&key).unwrap_or("?").to_string();
                    println!("♪ {} — {}", field(TagKey::Artist), field(TagKey::Title));
                }
                _ => {}
            }
        }
        let status = player.status();
        if let (PlaybackState::Playing, Some(sampled_at), 1..) =
            (status.state, status.clock_sampled_at, status.played_hardware_frames)
        {
            let sample = (sampled_at, status.played_hardware_frames);
            if first.is_none() && sampled_at >= warmup_until {
                first = Some(sample);
            }
            last = Some(sample);
        }
        if let Some(at) = arguments.pause_at
            && pause.is_none()
            && status.state == PlaybackState::Playing
            && started.elapsed().as_secs_f64() >= at
        {
            player.pause()?;
            pause = Some((Instant::now(), status.played_hardware_frames));
            println!("  ⏸ pause à {:.3} s", status.position_seconds);
            // Pendant la pause, l'horloge ne doit pas avancer (au plus la fin de la période en cours).
            std::thread::sleep(Duration::from_secs(1));
            let paused = player.status();
            println!(
                "  ⏵ reprise : horloge {} → {} trames pendant 1 s de pause (état {:?})",
                status.played_hardware_frames, paused.played_hardware_frames, paused.state
            );
            player.resume()?;
            // Le rythme se mesure hors pause : on repart de zéro.
            first = None;
            last = None;
            warmup_until = Instant::now() + Duration::from_millis(500);
            continue;
        }
        if arguments.next_at.is_some_and(|at| started.elapsed().as_secs_f64() >= at) {
            arguments.next_at = None;
            println!("  ⏭ piste suivante à {:.3} s", status.position_seconds);
            player.next()?;
        }
        if let Some((_, to)) = arguments.seek_at.filter(|&(at, _)| started.elapsed().as_secs_f64() >= at) {
            arguments.seek_at = None;
            println!("  ⇥ déplacement de {:.3} s à {to:.3} s", status.position_seconds);
            player.seek(to)?;
        }
        if last_print.elapsed() >= Duration::from_secs(1) {
            last_print = Instant::now();
            let duration = status.duration_seconds.map(|d| format!(" / {d:.2} s")).unwrap_or_default();
            println!(
                "  position {:.3} s{duration} — horloge {} trames, latence {} trames, tampon {:.1} s",
                status.position_seconds, status.played_hardware_frames, status.latency_frames, status.buffered_seconds
            );
        }
    }
    let status = player.status();
    player.stop()?;
    println!("Position finale : {:.3} s", status.position_seconds);
    if let (Some((t0, f0)), Some((t1, f1)), true) = (first, last, rate > 0) {
        let wall = t1.duration_since(t0).as_secs_f64();
        if wall > 0.5 && f1 >= f0 {
            let audio = (f1 - f0) as f64 / f64::from(rate);
            println!(
                "Rythme de l'horloge matérielle : {:.5} ({:.3} s jouées en {:.3} s, écart {:+.1} ms)",
                audio / wall,
                audio,
                wall,
                (audio - wall) * 1000.0
            );
        }
    }
    match failure {
        Some(message) => Err(io::Error::other(message)),
        None => Ok(()),
    }
}
