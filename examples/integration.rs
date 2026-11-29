//! Intégration dans une application (serveur de musique, lecteur) : scan de la
//! bibliothèque, flux HTTP d'une piste, lecteur partagé piloté depuis plusieurs threads.
//!
//! ```text
//! cargo run --release --example integration -- <dossier>          scan + flux, sans son
//! cargo run --release --example integration -- <dossier> --play   joue les 3 premières pistes
//! ```
use karbon_audio::prelude::*;
use std::io::Read;
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let root = args.next().expect("dossier de musique attendu");
    let play = args.any(|arg| arg == "--play");

    // 1. Scan : fiches remises au fil de l'eau (insertion en base par lots), fichiers
    //    inchangés sautés (ici aucun : pas de base), annulable depuis un autre thread.
    let scanner = LibraryScanner::new().skip_unchanged(|_stamp| false);
    let mut tracks = Vec::new();
    let summary = scanner.scan(&root, |event, progress| match event {
        ScanEvent::Track(track) => {
            println!(
                "[{}/{}] {} — {} ({}, {} Hz, {:.0} s)",
                progress.done,
                progress.total,
                track.artist.as_deref().unwrap_or("?"),
                track.title.as_deref().unwrap_or("?"),
                track.audio_format,
                track.sample_rate,
                track.duration_seconds.unwrap_or(0.0)
            );
            tracks.push(*track);
        }
        ScanEvent::Failed { path, error } => eprintln!("{} : {error}", path.display()),
        ScanEvent::Unchanged(_) => {}
    });
    println!("{} pistes dans {} fichiers ({} illisibles) en {:?}", summary.tracks, summary.files, summary.failed, summary.elapsed);
    let Some(first) = tracks.first() else { return Ok(()) };

    // 2. Streaming : tel quel si le navigateur sait le lire, FLAC sinon (DSD, SACD, APE…).
    //    Dans un serveur, ce `Read` est consommé dans un thread bloquant (voir docs/integration.md).
    let mut stream = open_stream(first, &StreamOptions::default())?;
    let (mime, length, transcoded) = (stream.mime_type(), stream.content_length(), stream.is_transcoded());
    let mut sent = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        sent += count as u64;
    }
    println!("flux de « {} » : {mime}, {sent} octets, longueur annoncée {length:?}, transcodé : {transcoded}", first.path.display());

    if !play {
        return Ok(());
    }

    // 3. Lecteur : poignée clonable (Clone + Send + Sync), file avec identifiants,
    //    événements par abonnement (bloquant, avec délai ou `async`).
    let player = AudioPlayer::with_options(PlayerOptions { crossfade: None, ..PlayerOptions::default() })?;
    let events = player.subscribe();
    let ids = player.play_all(tracks.iter().take(3), 0)?;
    println!("file : {ids:?}");

    let remote = player.clone();
    std::thread::spawn(move || {
        // Un autre thread (requête HTTP, télécommande) pilote le même lecteur.
        std::thread::sleep(Duration::from_secs(5));
        let _ = remote.set_volume(0.8);
    });

    loop {
        match events.next_timeout(Duration::from_secs(1)) {
            Some(PlayerEvent::TrackStarted { item, path, hardware, gapless }) => {
                println!("▶ {item:?} {} — {} Hz, exclusif : {}, sans blanc : {gapless}", path.display(), hardware.sample_rate, hardware.exclusive);
            }
            Some(PlayerEvent::Error { path, message, .. }) => eprintln!("erreur {path:?} : {message}"),
            Some(PlayerEvent::QueueFinished) => break,
            Some(_) => {}
            None => {
                let status = player.status();
                println!("  {:?} {:.1} / {:.1} s, tampon {:.1} s", status.state, status.position_seconds, status.duration_seconds.unwrap_or(0.0), status.buffered_seconds);
            }
        }
    }
    Ok(())
}
