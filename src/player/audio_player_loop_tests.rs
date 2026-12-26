//! Boucle A-B dans le lecteur entier : chaque trame porte son numéro, le flux reçu par la
//! sortie donne donc le chemin parcouru dans la piste.

use super::*;
use crate::player::LoopRange;

const RATE: usize = 44_100;
/// Fondu anti-pop d'une reprise.
const FADE: usize = RATE * 5 / 1000;

/// WAV 24 bits stéréo dont l'échantillon est le numéro de la trame (plus `offset`), négatif à droite.
fn counter(directory: &Path, name: &str, frames: usize, offset: usize) -> PathBuf {
    counter_path(directory, name, &[(offset, offset + frames)])
}

/// Même fichier pour un chemin quelconque : la référence d'une boucle déroulée.
fn counter_path(directory: &Path, name: &str, path: &[(usize, usize)]) -> PathBuf {
    let frames = path.iter().map(|(from, to)| to - from).sum();
    let file = wav_pcm(directory, name, 2, RATE as u32, 24, frames);
    let mut bytes = std::fs::read(&file).unwrap();
    let data = bytes.len() - frames * 6;
    for (slot, value) in bytes[data..].chunks_mut(6).zip(path.iter().flat_map(|&(from, to)| from..to)) {
        slot[..3].copy_from_slice(&(value as i32).to_le_bytes()[..3]);
        slot[3..].copy_from_slice(&(-(value as i32)).to_le_bytes()[..3]);
    }
    std::fs::write(&file, bytes).unwrap();
    file
}

/// Passages de la piste reçus par la sortie, dans l'ordre : `[début, fin[`. `faded` :
/// premières trames atténuées, à ignorer.
fn passages(samples: &[Vec<f64>], faded: usize) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (left, right) in samples[0].iter().zip(&samples[1]).skip(faded) {
        assert_eq!(*left, -*right, "canaux décalés");
        let frame = (left * 8_388_608.0) as usize;
        match found.last_mut() {
            Some((_, end)) if *end == frame => *end += 1,
            _ => found.push((frame, frame + 1)),
        }
    }
    found
}

fn range(start: usize, end: Option<usize>) -> Option<LoopRange> {
    Some(LoopRange::new(start as f64 / RATE as f64, end.map(|end| end as f64 / RATE as f64)))
}

/// Attend `count` retours au début ; renvoie les événements vus.
fn laps(events: &EventSubscription, count: usize) -> Vec<PlayerEvent> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while seen.iter().filter(|event| matches!(event, PlayerEvent::Looped { .. })).count() < count {
        assert!(Instant::now() < deadline, "la boucle ne tourne pas : {seen:?}");
        seen.extend(events.next_timeout(Duration::from_millis(20)));
    }
    seen
}

fn looped(events: &[PlayerEvent]) -> usize {
    events.iter().filter(|event| matches!(event, PlayerEvent::Looped { .. })).count()
}

fn wait_position(player: &AudioPlayer, frame: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while player.status().position_seconds < frame as f64 / RATE as f64 {
        assert!(Instant::now() < deadline, "position jamais atteinte : {:?}", player.status());
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_applied(player: &AudioPlayer, range: Option<LoopRange>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while player.status().loop_range != range {
        assert!(Instant::now() < deadline, "boucle jamais prise en compte");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Un passage `[0, end[`, puis `[start, end[` à chaque tour, puis de `start` à la fin.
fn unrolled(start: usize, end: usize, laps: usize, total: usize) -> Vec<(usize, usize)> {
    let mut path = vec![(0, end)];
    path.extend(std::iter::repeat_n((start, end), laps - 1));
    path.push((start, total));
    path
}

#[test]
fn a_loop_turns_to_the_exact_frame_then_lets_the_next_track_follow() {
    let directory = TempDir::new("loop-exact");
    let first = counter(&directory.0, "a.wav", 90_000, 0);
    let second = counter(&directory.0, "b.wav", 30_000, 1_000_000);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all([&first, &second], 0).unwrap();
    assert!(player.set_loop(items[0], range(20_011, Some(60_007))).unwrap());
    let mut seen = laps(&events, 4);
    assert_eq!(player.status().loop_range, range(20_011, Some(60_007)));
    player.set_loop(items[0], None).unwrap();
    seen.extend(until_finished(&events));
    let recorded = recorded.lock().unwrap();
    let found = passages(&recorded.samples, 0);
    let turns = looped(&seen);
    let mut wanted = unrolled(20_011, 60_007, turns, 90_000);
    wanted.push((1_000_000, 1_030_000));
    assert_eq!(found, wanted, "après B - 1 vient A, sans trou ni doublon");
    assert_eq!(recorded.opened.len(), 1);
    assert_eq!(started_paths(&seen), [(first.clone(), false), (second.clone(), true)], "aucun nouveau départ à chaque tour");
    assert_eq!(seen.iter().filter(|event| matches!(event, PlayerEvent::TrackEnded { .. })).count(), 2);
    let position = 20_011.0 / RATE as f64;
    assert!(seen.iter().all(|event| !matches!(event, PlayerEvent::Looped { position_seconds, .. } if *position_seconds != position)));
}

#[test]
fn a_loop_without_end_returns_before_the_next_track() {
    let directory = TempDir::new("loop-open");
    let first = counter(&directory.0, "a.wav", 60_000, 0);
    let second = counter(&directory.0, "b.wav", 20_000, 1_000_000);
    let crossfade = Some(CrossfadeSettings { duration_ms: 200, skip_same_album: false });
    for options in [options(), PlayerOptions { crossfade, ..options() }] {
        let (opener, recorded) = mock(None, true);
        let player = AudioPlayer::with_opener(options, opener).unwrap();
        let events = player.subscribe();
        let items = player.play_all([&first, &second], 0).unwrap();
        player.set_loop(items[0], range(10_000, None)).unwrap();
        let seen = laps(&events, 5);
        assert_eq!(started_paths(&seen).len(), 1, "la suivante attend");
        player.set_loop(items[0], None).unwrap();
        let ended = until_finished(&events);
        assert_eq!(started_paths(&ended), [(second.clone(), true)]);
        let recorded = recorded.lock().unwrap();
        let found = passages(&recorded.samples[..].iter().map(|plane| plane[..60_000 + 4 * 50_000].to_vec()).collect::<Vec<_>>(), 0);
        assert_eq!(found, [vec![(0, 60_000)], vec![(10_000, 60_000); 4]].concat(), "ni fondu ni blanc au retour");
    }
}

#[test]
fn a_loop_set_moved_and_removed_while_playing_is_never_heard() {
    let directory = TempDir::new("loop-live");
    // Tout est décodé d'avance, suivante comprise, quand la boucle arrive.
    let options = PlayerOptions { buffer_seconds: 30.0, ..options() };
    let first = counter(&directory.0, "a.wav", 600_000, 0);
    let second = counter(&directory.0, "b.wav", 20_000, 1_000_000);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all([&first, &second], 0).unwrap();
    wait_position(&player, 30_000);
    let flushes = recorded.lock().unwrap().flushes;
    player.set_loop(items[0], range(100_003, Some(200_001))).unwrap();
    laps(&events, 2);
    // Fin repoussée, puis début déplacé, puis boucle retirée.
    player.set_loop(items[0], range(100_003, Some(260_002))).unwrap();
    laps(&events, 2);
    player.set_loop(items[0], range(150_005, Some(260_002))).unwrap();
    laps(&events, 2);
    player.set_loop(items[0], None).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.flushes, flushes, "rien à vider : la carte n'avait pas encore la suite");
    let found = passages(&recorded.samples, 0);
    assert_eq!(found[0], (0, 200_001));
    assert_eq!(found[found.len() - 1], (1_000_000, 1_020_000));
    assert_eq!(found[found.len() - 2].1, 600_000, "retirée : jusqu'au bout");
    for pair in found[..found.len() - 1].windows(2) {
        assert!([100_003, 150_005].contains(&pair[1].0) && [200_001, 260_002].contains(&pair[0].1), "{found:?}");
    }
    let ends: Vec<usize> = found.iter().map(|passage| passage.1).collect();
    assert!(ends.is_sorted(), "{found:?}");
    let starts: Vec<usize> = found[1..].iter().map(|passage| passage.0).collect();
    assert!(starts.is_sorted(), "{found:?}");
}

#[test]
fn seeking_past_the_end_plays_the_rest_then_returns_to_the_start() {
    let directory = TempDir::new("loop-seek");
    let path = counter(&directory.0, "a.wav", 300_000, 0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    player.set_loop(item, range(22_050, Some(66_150))).unwrap();
    laps(&events, 1);
    player.seek(4.0).unwrap();
    let mut seen = laps(&events, 1);
    // Le premier retour vu peut dater d'avant le déplacement.
    seen.extend(laps(&events, 3));
    player.set_loop(item, None).unwrap();
    until_finished(&events);
    let found = passages(&recorded.lock().unwrap().samples, FADE);
    assert_eq!(found[0], (4 * RATE + FADE, 300_000), "jusqu'à la fin de la piste");
    assert_eq!(found[1], (22_050, 66_150), "puis la boucle");
    assert_eq!(found.last().unwrap(), &(22_050, 300_000));
}

#[test]
fn an_end_set_where_one_just_passed_returns_at_once() {
    let directory = TempDir::new("loop-now");
    let path = counter(&directory.0, "a.wav", 600_000, 0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    wait_position(&player, 200_000);
    // « B = maintenant » : la musique a un peu avancé depuis.
    let now = (player.status().position_seconds * RATE as f64) as usize;
    player.set_loop(item, range(50_000, Some(now))).unwrap();
    // Le retour immédiat est annoncé aussi.
    laps(&events, 3);
    player.set_loop(item, None).unwrap();
    until_finished(&events);
    let found = passages(&recorded.lock().unwrap().samples, FADE);
    assert_eq!(found[..2], [(50_000 + FADE, now), (50_000, now)]);
    assert_eq!(found.last().unwrap(), &(50_000, 600_000));
}

#[test]
fn a_loop_on_a_cue_track_counts_from_the_start_of_the_track() {
    let directory = TempDir::new("loop-cue");
    let album = counter(&directory.0, "album.wav", 176_400, 0);
    // Piste de 1 à 3 s : la boucle de 0,5 à 1 s y joue de 1,5 à 2 s du fichier.
    let tracks = [(75, Some(225)), (225, None)].map(|(start, end)| TrackRef::with_range(&album, TrackRange::new(start, end)));
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all(tracks.clone(), 0).unwrap();
    player.set_loop(items[0], range(22_050, Some(44_100))).unwrap();
    let mut seen = laps(&events, 3);
    player.set_loop(items[0], None).unwrap();
    seen.extend(until_finished(&events));
    let found = passages(&recorded.lock().unwrap().samples, 0);
    let mut wanted = vec![(44_100, 88_200)];
    wanted.extend(std::iter::repeat_n((66_150, 88_200), looped(&seen) - 1));
    wanted.push((66_150, 176_400));
    assert_eq!(found, wanted, "la piste suivante enchaîne dans le même fichier");

    // Sans fin : celle de la piste, pas celle du fichier.
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all(tracks, 0).unwrap();
    player.set_loop(items[0], range(44_100, None)).unwrap();
    laps(&events, 3);
    assert_eq!(passages(&recorded.lock().unwrap().samples, 0)[..3], [(44_100, 132_300), (88_200, 132_300), (88_200, 132_300)]);
}

#[test]
fn a_loop_keeps_the_dop_stream_unbroken() {
    let directory = TempDir::new("loop-dop");
    let path = dsf_pattern(&directory.0, "a.dsf", 200);
    let plane = dsd_left_channel(&path);
    let rate = 2_822_400.0;
    let options = PlayerOptions { dsd_buffer_seconds: 5.0, ..options() };
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    // Posée en cours de lecture, sur des bornes qui ne tombent pas sur une trame DoP.
    wait_position(&player, RATE / 10);
    player.set_loop(item, Some(LoopRange::new(0.300_001, Some(1.200_003)))).unwrap();
    let mut seen = laps(&events, 4);
    player.set_loop(item, None).unwrap();
    seen.extend(until_finished(&events));
    let recorded = recorded.lock().unwrap();
    assert_eq!((recorded.opened.len(), recorded.opened[0].dop), (1, true));
    let byte = |seconds: f64| (seconds * rate / 16.0) as usize * 2;
    let (start, end) = (byte(0.300_001), byte(1.200_003));
    let mut wanted = plane[..end].to_vec();
    for _ in 1..looped(&seen) {
        wanted.extend_from_slice(&plane[start..end]);
    }
    wanted.extend_from_slice(&plane[start..]);
    let music: Vec<u8> = dop_left_channel(&recorded.dop).into_iter().filter(|&byte| byte != 0x69).collect();
    assert_eq!(music.len(), wanted.len());
    assert!(music == wanted, "octets DSD de la boucle déroulée, marqueurs alternés");
}

/// Joue `path` en bouclant, puis la même musique déroulée dans un fichier ; les flux reçus.
fn looped_and_reference(directory: &Path, path: &Path, bounds: (usize, usize), total: usize, run: &dyn Fn() -> (AudioPlayer, Arc<Mutex<Recorded>>)) -> [Vec<Vec<f64>>; 2] {
    let (player, recorded) = run();
    let events = player.subscribe();
    let item = player.play(path).unwrap();
    player.set_loop(item, range(bounds.0, Some(bounds.1))).unwrap();
    let mut seen = laps(&events, 3);
    player.set_loop(item, None).unwrap();
    seen.extend(until_finished(&events));
    let heard = recorded.lock().unwrap().samples.clone();
    let source = std::fs::read(path).unwrap();
    let data = source.len() - total * 6;
    let mut file = source[..data].to_vec();
    for (from, to) in unrolled(bounds.0, bounds.1, looped(&seen), total) {
        file.extend_from_slice(&source[data + from * 6..data + to * 6]);
    }
    let size = (file.len() - data) as u32;
    file[data - 4..data].copy_from_slice(&size.to_le_bytes());
    let reference = directory.join("reference.wav");
    std::fs::write(&reference, file).unwrap();
    let (player, recorded) = run();
    let events = player.subscribe();
    player.play(&reference).unwrap();
    until_finished(&events);
    let wanted = recorded.lock().unwrap().samples.clone();
    [heard, wanted]
}

#[test]
fn a_resampled_loop_sounds_like_the_unrolled_file() {
    let directory = TempDir::new("loop-resampled");
    let path = counter(&directory.0, "a.wav", 150_000, 0);
    let run = || {
        let (opener, recorded) = mock(Some(vec![48_000]), true);
        let mut options = options();
        options.output.exclusive = true;
        (AudioPlayer::with_opener(options, opener).unwrap(), recorded)
    };
    let [heard, wanted] = looped_and_reference(&directory.0, &path, (30_001, 90_011), 150_000, &run);
    assert!(heard[0].len().abs_diff(wanted[0].len()) <= 1, "{} trames au lieu de {}", heard[0].len(), wanted[0].len());
    let error = heard[0].iter().zip(&wanted[0]).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(error < 1e-5, "écart {error} : le rééchantillonneur ne doit pas voir le raccord");
}

#[test]
fn a_dsd_loop_converted_to_pcm_sounds_like_the_unrolled_file() {
    let directory = TempDir::new("loop-dsd-pcm");
    let path = dsf_pattern(&directory.0, "a.dsf", 200);
    let (opener, recorded) = mock(None, false);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    // 0,3 → 1,2 s, posée pendant la lecture : le passage redécodé repart de filtres amorcés.
    wait_position(&player, RATE / 10);
    player.set_loop(item, Some(LoopRange::new(0.3, Some(1.2)))).unwrap();
    laps(&events, 2);
    let heard = recorded.lock().unwrap().samples[0].clone();
    drop(player);
    let (opener, recorded) = mock(None, false);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    player.play(&path).unwrap();
    until_finished(&events);
    let plain = recorded.lock().unwrap().samples[0].clone();
    let (start, end) = (52_920, 211_680);
    let level = plain.iter().fold(0.0f64, |peak, value| peak.max(value.abs()));
    // Le premier passage est celui du fichier, sans trace de la pose de la boucle.
    let error = heard[..end - 200].iter().zip(&plain).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(error < 1e-5 * level.max(1.0), "écart {error}");
    // Loin des raccords, chaque tour est celui du fichier.
    let error = heard[end + 200..end + (end - start) - 200].iter().zip(&plain[start + 200..]).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(error < 1e-5 * level.max(1.0), "écart au second tour {error}");
}

#[test]
fn a_stretched_loop_keeps_turning_and_its_position() {
    let directory = TempDir::new("loop-speed");
    // 441 Hz : une boucle de périodes entières, le raccord ne s'entend pas.
    let path = sine_wav(&directory.0, "a.wav", 400_000, 441.0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { speed: 1.5, ..options() }, opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    player.set_loop(item, range(50_000, Some(150_000))).unwrap();
    wait_started(&events);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut turns = 0;
    while turns < 4 {
        assert!(Instant::now() < deadline);
        let position = player.status().position_seconds * RATE as f64;
        assert!(position < 150_000.0 + 3_000.0, "position au-delà de B : {position}");
        turns += usize::from(matches!(events.next_timeout(Duration::from_millis(1)), Some(PlayerEvent::Looped { .. })));
    }
    player.set_loop(item, None).unwrap();
    until_finished(&events);
    let recorded = recorded.lock().unwrap();
    let step = recorded.samples[0][500..].windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f64::max);
    assert!(step < 0.05, "saut de {step} au retour");
}

#[test]
fn the_position_returns_when_the_loop_is_heard() {
    let directory = TempDir::new("loop-lag");
    let path = counter(&directory.0, "a.wav", 400_000, 0);
    // Une seconde de retard, comme un appareil AirPlay.
    let (opener, _recorded) = mock_with_lag(None, true, RATE as u64);
    let player = AudioPlayer::with_opener(PlayerOptions { buffer_seconds: 5.0, ..options() }, opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    player.set_loop(item, range(60_000, Some(200_000))).unwrap();
    wait_started(&events);
    let mut last = 0.0;
    let mut turns = 0;
    let deadline = Instant::now() + Duration::from_secs(20);
    while turns < 3 {
        assert!(Instant::now() < deadline);
        let position = player.status().position_seconds * RATE as f64;
        assert!(position <= 200_000.0, "position au-delà de B : {position}");
        if position < last {
            // Tout près de B, puis tout près de A.
            assert!(last > 180_000.0 && (60_000.0..90_000.0).contains(&position), "{last} puis {position}");
            turns += 1;
        }
        last = position;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(looped(&laps(&events, 2)) >= 2);
    assert_eq!(player.status().state, PlaybackState::Playing);
}

#[test]
fn a_loop_set_during_a_pause_waits_for_the_resume() {
    let directory = TempDir::new("loop-pause");
    let path = counter(&directory.0, "a.wav", 400_000, 0);
    for release in [None, Some(Duration::from_millis(30))] {
        let (opener, recorded) = mock(None, true);
        let player = AudioPlayer::with_opener(PlayerOptions { release_after_pause: release, ..options() }, opener).unwrap();
        let events = player.subscribe();
        let item = player.play(&path).unwrap();
        wait_position(&player, 100_000);
        player.pause().unwrap();
        paused(&player);
        if release.is_some() {
            released(&recorded);
        }
        let heard = player.status().position_seconds;
        // Fin posée juste avant l'endroit de la pause : la reprise part du début.
        let bounds = Some(LoopRange::new(1.0, Some(heard - 0.05)));
        player.set_loop(item, bounds).unwrap();
        wait_applied(&player, bounds);
        std::thread::sleep(Duration::from_millis(60));
        let status = player.status();
        assert_eq!((status.state, status.position_seconds), (PlaybackState::Paused, 1.0), "toujours en pause, au début de la boucle");
        player.resume().unwrap();
        laps(&events, 2);
        assert_eq!(player.status().loop_range, bounds, "la boucle survit à la sortie rouverte");
        // Pause pendant un tour : la reprise continue le tour.
        player.pause().unwrap();
        paused(&player);
        std::thread::sleep(Duration::from_millis(60));
        player.resume().unwrap();
        let seen = laps(&events, 2);
        assert!(started_paths(&seen).is_empty(), "pas de nouveau départ : {seen:?}");
        player.set_loop(item, None).unwrap();
        until_finished(&events);
    }
}

#[test]
fn a_track_already_left_by_the_decoder_comes_back_for_its_loop() {
    let directory = TempDir::new("loop-revive");
    // Pistes courtes : le décodage en a plusieurs d'avance, la première est refermée.
    let tracks: Vec<PathBuf> = (0..5).map(|n| counter(&directory.0, &format!("{n}.wav"), 60_000, n * 1_000_000)).collect();
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { buffer_seconds: 30.0, ..options() }, opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all(&tracks, 0).unwrap();
    wait_position(&player, 10_000);
    std::thread::sleep(Duration::from_millis(5));
    player.set_loop(items[0], range(20_001, Some(50_003))).unwrap();
    let mut seen = laps(&events, 3);
    player.set_loop(items[0], None).unwrap();
    seen.extend(until_finished(&events));
    let found = passages(&recorded.lock().unwrap().samples, 0);
    let mut wanted = unrolled(20_001, 50_003, looped(&seen), 60_000);
    wanted.extend((1..5).map(|n| (n * 1_000_000, n * 1_000_000 + 60_000)));
    assert_eq!(found, wanted);
    let started: Vec<PathBuf> = started_paths(&seen).into_iter().map(|(path, _)| path).collect();
    assert_eq!(started, tracks, "chaque piste annoncée une fois");
}

#[test]
fn a_loop_waits_for_its_track_and_leaves_the_others_alone() {
    let directory = TempDir::new("loop-other");
    let first = counter(&directory.0, "a.wav", 200_000, 0);
    let second = counter(&directory.0, "b.wav", 90_000, 1_000_000);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(PlayerOptions { buffer_seconds: 30.0, ..options() }, opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all([&first, &second], 0).unwrap();
    wait_position(&player, 20_000);
    // La suivante est déjà décodée quand sa boucle arrive.
    player.set_loop(items[1], range(30_001, Some(60_007))).unwrap();
    let seen = laps(&events, 3);
    assert_eq!(player.status().loop_range, range(30_001, Some(60_007)));
    assert_eq!(started_paths(&seen), [(first.clone(), false), (second.clone(), true)]);
    player.set_loop(items[1], None).unwrap();
    until_finished(&events);
    let found = passages(&recorded.lock().unwrap().samples, 0);
    assert_eq!(found[..3], [(0, 200_000), (1_000_000, 1_060_007), (1_030_001, 1_060_007)]);
    assert_eq!(found.last().unwrap(), &(1_030_001, 1_090_000));
}

#[test]
fn a_loop_survives_a_read_error() {
    let directory = TempDir::new("loop-errors");
    let path = counter(&directory.0, "a.wav", 200_000, 0);
    // Casse au milieu de la boucle, à la première ouverture.
    let (sources, opened) = breaking_sources(&path, 1, 100_000 * 6);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_output(options(), opener, Some(sources)).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    player.set_loop(item, range(50_000, Some(150_000))).unwrap();
    let mut seen = laps(&events, 2);
    player.set_loop(item, None).unwrap();
    seen.extend(until_finished(&events));
    assert!(*opened.lock().unwrap() >= 2, "piste rouverte");
    let found = passages(&recorded.lock().unwrap().samples, 0);
    assert_eq!(found, unrolled(50_000, 150_000, looped(&seen), 200_000));
}

#[test]
fn a_loop_goes_on_after_a_lost_output() {
    let directory = TempDir::new("loop-lost");
    let path = counter(&directory.0, "a.wav", 200_000, 0);
    // La première sortie lâche au second tour.
    let (opener, recorded) = failing_opener(1, 180_000);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    player.set_loop(item, range(50_000, Some(150_000))).unwrap();
    let mut seen = laps(&events, 4);
    player.set_loop(item, None).unwrap();
    seen.extend(until_finished(&events));
    assert!(seen.iter().any(|event| matches!(event, PlayerEvent::OutputLost { .. })), "{seen:?}");
    assert_eq!(started_paths(&seen).len(), 1, "{seen:?}");
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.opened.len(), 2);
    // Le dernier bloc de la première sortie est reçu en entier par la fausse carte.
    let found = passages(&recorded.samples.iter().map(|plane| plane[181_024 + FADE..].to_vec()).collect::<Vec<_>>(), 0);
    assert_eq!(found[0].1, 150_000, "{found:?}");
    assert!((50_000..=81_024 + FADE).contains(&found[0].0), "reprend dans le tour entendu : {found:?}");
    assert_eq!(found[1], (50_000, 150_000));
}

#[test]
fn a_loop_set_before_the_first_sound_keeps_the_asked_position() {
    let directory = TempDir::new("loop-before");
    let path = counter(&directory.0, "a.wav", 300_000, 0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    player.seek(2.0).unwrap();
    player.set_loop(item, range(100_000, Some(150_000))).unwrap();
    laps(&events, 2);
    player.set_loop(item, None).unwrap();
    until_finished(&events);
    let found = passages(&recorded.lock().unwrap().samples, FADE);
    assert_eq!(found[0].1, 150_000);
    assert!((88_200..=88_200 + FADE).contains(&found[0].0), "part de la position demandée : {found:?}");
    assert_eq!(found[1], (100_000, 150_000));
}

#[test]
fn invalid_loops_are_refused() {
    let directory = TempDir::new("loop-invalid");
    let path = counter(&directory.0, "a.wav", 40_000, 0);
    let (opener, recorded) = mock(None, true);
    let player = AudioPlayer::with_opener(options(), opener).unwrap();
    let events = player.subscribe();
    let item = player.play(&path).unwrap();
    for bad in [LoopRange::new(-1.0, None), LoopRange::new(f64::NAN, None), LoopRange::new(2.0, Some(1.0)), LoopRange::new(1.0, Some(1.01))] {
        assert_eq!(player.set_loop(item, Some(bad)).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad:?}");
    }
    assert!(!player.set_loop(QueueItemId(9_999), range(0, None)).unwrap(), "entrée inconnue");
    // Début au-delà de la fin de la piste : rien à boucler.
    assert!(player.set_loop(item, range(80_000, None)).unwrap());
    until_finished(&events);
    assert_eq!(passages(&recorded.lock().unwrap().samples, 0), [(0, 40_000)]);
}

#[test]
fn a_reopened_track_continues_its_resampled_sound() {
    let directory = TempDir::new("loop-revive-rate");
    // Sinusoïde de périodes entières : le moindre raccord de filtre ferait un saut.
    let tracks: Vec<PathBuf> = (0..5).map(|n| sine_wav(&directory.0, &format!("{n}.wav"), 88_200, 441.0)).collect();
    let (opener, recorded) = mock(Some(vec![48_000]), true);
    let mut options = PlayerOptions { buffer_seconds: 30.0, ..options() };
    options.output.exclusive = true;
    let player = AudioPlayer::with_opener(options, opener).unwrap();
    let events = player.subscribe();
    let items = player.play_all(&tracks, 0).unwrap();
    wait_position(&player, 5_000);
    // Deux poses de suite, la seconde plus tôt que la première.
    player.set_loop(items[0], range(20_000, Some(80_000))).unwrap();
    std::thread::sleep(Duration::from_millis(3));
    player.set_loop(items[0], range(20_000, Some(70_000))).unwrap();
    laps(&events, 3);
    let samples = recorded.lock().unwrap().samples[0].clone();
    let omega = 2.0 * std::f64::consts::PI * 441.0 / 48_000.0;
    let bend = samples[500..].windows(3).map(|three| (three[0] + three[2] - 2.0 * omega.cos() * three[1]).abs()).fold(0.0, f64::max);
    assert!(bend < 2e-4, "cassure de {bend}");
}

/// Boucles posées, déplacées et retirées au hasard : le chemin suivi reste toujours légal.
#[test]
fn random_loop_changes_never_break_the_path() {
    let directory = TempDir::new("loop-random");
    let total = 160_000;
    let first = counter(&directory.0, "a.wav", total, 0);
    let second = counter(&directory.0, "b.wav", 20_000, 1_000_000);
    let rounds: u64 = std::env::var("LOOP_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(6);
    for seed in 1..=rounds {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut random = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % limit as u64) as usize
        };
        let buffer_seconds = [0.3, 2.0, 30.0][random(3)];
        let (opener, recorded) = mock(None, true);
        let player = AudioPlayer::with_opener(PlayerOptions { buffer_seconds, ..options() }, opener).unwrap();
        let events = player.subscribe();
        let items = player.play_all([&first, &second], 0).unwrap();
        wait_started(&events);
        let mut set = Vec::new();
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(random(60) as u64));
            if random(5) == 0 {
                player.set_loop(items[0], None).unwrap();
                continue;
            }
            let start = random(total - 20_000);
            let end = (random(4) > 0).then(|| start + 10_000 + random(total - start - 10_000));
            player.set_loop(items[0], range(start, end)).unwrap();
            set.push((start, end.unwrap_or(total)));
            if random(6) == 0 {
                player.seek(random(total) as f64 / RATE as f64).unwrap();
            }
        }
        std::thread::sleep(Duration::from_millis(random(80) as u64));
        // File finie avant la dernière pose : rien à vérifier.
        if std::iter::from_fn(|| events.next_timeout(Duration::ZERO)).any(|event| event == PlayerEvent::QueueFinished) {
            continue;
        }
        player.set_loop(items[0], None).unwrap();
        until_finished(&events);
        let found = passages(&recorded.lock().unwrap().samples, FADE);
        for pair in found.windows(2) {
            let (left, reached) = (pair[0].1, pair[1].0);
            let next = left == total && reached == 1_000_000;
            let back = set.iter().any(|&(start, end)| start == reached && (left == end || left == total));
            assert!(next || back, "tirage {seed} : de {left} à {reached}, boucles {set:?}, {found:?}");
        }
        assert_eq!(found.last().unwrap().1, 1_020_000, "tirage {seed} : {found:?}");
    }
}
