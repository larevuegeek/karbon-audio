use super::*;
use crate::decoder::{DecoderOptions, open_audio_decoder};
use std::sync::atomic::{AtomicUsize, Ordering};

const RATE: u32 = 48_000;

/// Compteur de trames : l'échantillon `n` vaut `n`. Blocs de `block` trames, déplacement qui
/// prend `delay`.
struct Counter {
    position: u64,
    total: u64,
    block: u64,
    delay: Duration,
    planes: Vec<Vec<i32>>,
}

impl Counter {
    fn new(total: u64, block: u64) -> Self {
        Self { position: 0, total, block, delay: Duration::ZERO, planes: vec![Vec::new()] }
    }
}

impl AudioDecoder for Counter {
    fn spec(&self) -> AudioSpec {
        AudioSpec { sample_rate: RATE, channels: 1, format: SampleFormat::Int { bits: 32 } }
    }
    fn total_frames(&self) -> Option<u64> {
        Some(self.total)
    }
    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let end = (self.position + self.block).min(self.total);
        if end == self.position {
            return Ok(None);
        }
        self.planes[0] = (self.position..end).map(|frame| frame as i32).collect();
        let frames = (end - self.position) as usize;
        self.position = end;
        Ok(Some(AudioBlock { spec: self.spec(), frames, planes: AudioPlanes::Int(&self.planes) }))
    }
    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        std::thread::sleep(self.delay);
        self.position = frame.min(self.total);
        Ok(self.position)
    }
}

/// Au moins `frames` trames lues (moins si la piste finit).
fn read(decoder: &mut LoopDecoder, frames: usize) -> Vec<u64> {
    let mut read = Vec::new();
    while read.len() < frames {
        let Some(block) = decoder.next_block().unwrap() else { break };
        read.extend(block.int_plane(0).unwrap().iter().map(|&frame| frame as u64));
    }
    read
}

/// Piste jouée selon la boucle, depuis `from`, sur `frames` trames.
fn expected(from: u64, range: (u64, Option<u64>), total: u64, frames: usize) -> Vec<u64> {
    let mut position = from;
    let mut stop = range.1.filter(|&end| from < end).unwrap_or(total);
    (0..frames)
        .map(|_| {
            if position == stop {
                position = range.0;
                stop = range.1.unwrap_or(total);
            }
            position += 1;
            position - 1
        })
        .collect()
}

#[test]
fn the_frame_after_the_end_is_exactly_the_start() {
    for block in [1, 7, 100, 4096] {
        for range in [(0, None), (250, None), (250, Some(700)), (0, Some(700)), (999, None)] {
            let (mut decoder, state) = LoopDecoder::new(Box::new(Counter::new(1000, block)), None);
            lock(&state).set_range(Some(range));
            let read = read(&mut decoder, 5000);
            assert_eq!(read, expected(0, range, 1000, read.len()), "blocs de {block}, boucle {range:?}");
        }
    }
}

#[test]
fn seeking_past_the_end_plays_to_the_track_end_then_loops() {
    let (mut decoder, state) = LoopDecoder::new(Box::new(Counter::new(1000, 64)), None);
    lock(&state).set_range(Some((250, Some(700))));
    for from in [700, 701, 999] {
        decoder.seek(from).unwrap();
        let read = read(&mut decoder, 3000);
        assert_eq!(read, expected(from, (250, Some(700)), 1000, read.len()), "depuis {from}");
    }
}

#[test]
fn a_loop_that_gives_nothing_ends_the_track() {
    let (mut decoder, state) = LoopDecoder::new(Box::new(Counter::new(1000, 64)), None);
    lock(&state).set_range(Some((1000, None)));
    assert_eq!(read(&mut decoder, 5000).len(), 1000);
}

#[test]
fn rewinding_follows_the_same_path_then_the_new_loop() {
    let (mut decoder, state) = LoopDecoder::new(Box::new(Counter::new(1000, 64)), None);
    let old = (250, Some(700));
    lock(&state).set_range(Some(old));
    let past = read(&mut decoder, 3000);
    // Tour en cours à 1 200 trames lues : 250 + (1 200 − 1 150) = 300.
    for (start, hold, new) in [(1200, 1200, Some((400, Some(600)))), (1100, 1200, Some((400, Some(600)))), (690, 1160, None), (0, 700, Some((10, Some(500))))] {
        let previous = lock(&state).clone();
        {
            let mut state = lock(&state);
            state.rewind(start, hold);
            state.set_range(new);
        }
        let again = read(&mut decoder, 2500);
        let held = (hold - start) as usize;
        assert_eq!(again[..held], past[start as usize..hold as usize], "même chemin jusqu'à {hold}");
        let from = expected(0, old, 1000, hold as usize + 1)[hold as usize];
        let rest = match new {
            Some(range) => expected(from, range, 1000, again.len() - held),
            None => (from..1000).collect(),
        };
        assert_eq!(again[held..], rest, "{start} puis {hold}, boucle {new:?}");
        *lock(&state) = previous;
    }
}

#[test]
fn a_slow_return_is_prepared_by_a_second_decoder() {
    let delay = Duration::from_millis(250);
    let slow = move || -> Box<dyn AudioDecoder> { Box::new(Counter { delay, ..Counter::new(10_000, 100) }) };
    let opened = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&opened);
    let opener: DecoderOpener = Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(slow())
    });
    let (mut decoder, state) = LoopDecoder::new(slow(), Some(opener));
    let range = (1000, Some(5000));
    lock(&state).set_range(Some(range));
    let mut frames = Vec::new();
    let mut returns = Vec::new();
    while returns.len() < 5 {
        let laps = lock(&state).recent_jumps().count();
        let started = Instant::now();
        let block = decoder.next_block().unwrap().unwrap();
        frames.extend(block.int_plane(0).unwrap().iter().map(|&frame| frame as u64));
        if laps > returns.len() {
            returns.push(started.elapsed());
        }
        // Un tour dure plus longtemps que le déplacement.
        std::thread::sleep(Duration::from_millis(8));
    }
    assert_eq!(frames, expected(0, range, 10_000, frames.len()), "toujours à la trame près");
    assert!(returns[0] >= delay, "premier retour direct : {returns:?}");
    assert!(returns[1..].iter().all(|time| *time < Duration::from_millis(50)), "retours suivants déjà prêts : {returns:?}");
    assert_eq!(opened.load(Ordering::SeqCst), 1, "les deux décodeurs se relaient");
}

/// Fichiers réels (MP3, AAC, Opus, Vorbis, FLAC, WMA, APE…) : `LOOP_FILES=<dossier>
/// cargo test --release looped_files -- --ignored --nocapture`.
#[test]
#[ignore = "fichiers locaux : LOOP_FILES=<dossier>"]
fn looped_files_match_a_plain_decode() {
    let samples = |decoder: &mut dyn AudioDecoder, limit: usize| {
        let mut samples: Vec<f64> = Vec::new();
        while samples.len() < limit {
            let Some(block) = decoder.next_block().unwrap() else { break };
            let scale = if let SampleFormat::Int { bits } = block.spec.format { (1u64 << (bits - 1)) as f64 } else { 1.0 };
            match block.int_plane(0) {
                Some(plane) => samples.extend(plane.iter().map(|&sample| f64::from(sample) / scale)),
                None => samples.extend(block.float_plane(0).unwrap().iter().map(|&sample| f64::from(sample))),
            }
        }
        samples
    };
    let directory = std::env::var("LOOP_FILES").expect("LOOP_FILES");
    let mut failures = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let Ok(mut plain) = open_audio_decoder(&path, DecoderOptions::default()) else { continue };
        let rate = plain.spec().sample_rate as usize;
        let whole = samples(plain.as_mut(), usize::MAX);
        for (start, end) in [(whole.len() / 3 + 17, Some(whole.len() * 2 / 3 + 5)), (rate + 1, None), (0, Some(whole.len() / 2 + 3))] {
            let (mut decoder, state) = LoopDecoder::new(open_audio_decoder(&path, DecoderOptions::default()).unwrap(), None);
            lock(&state).set_range(Some((start as u64, end.map(|end| end as u64))));
            let stop = end.unwrap_or(whole.len());
            let looped = samples(&mut decoder, stop + 3 * (stop - start));
            let mut wanted = whole[..stop].to_vec();
            while wanted.len() < looped.len() {
                wanted.extend_from_slice(&whole[start..stop]);
            }
            let error = looped.iter().zip(&wanted).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
            let mut timed = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
            samples(timed.as_mut(), stop.saturating_sub(4096));
            let started = Instant::now();
            timed.seek(start as u64).unwrap();
            timed.next_block().unwrap();
            let elapsed = started.elapsed().as_secs_f64() * 1e3;
            // Décalage qui colle le mieux après B : 0 = A exact, même quand le codec tire du bruit au sort.
            let window = (stop - start).min(4000);
            let distance = |shift: i64| -> f64 {
                let from = start as i64 + shift;
                let other = |i: usize| usize::try_from(from + i as i64).ok().and_then(|at| whole.get(at)).copied();
                (0..window).map(|i| (looped[stop + i] - other(i).unwrap_or(0.0)).powi(2)).sum()
            };
            let shift = (0..=3000).flat_map(|shift| [shift, -shift]).min_by(|a, b| distance(*a).total_cmp(&distance(*b)));
            let shift = shift.unwrap();
            let name = path.file_name().unwrap().to_string_lossy();
            println!("{name:28} {start:>8}..{stop:<8} décalage {shift}, écart max {error:.2e}, retour en {elapsed:.1} ms");
            // Matroska date ses blocs à la milliseconde : le retour y est à quelques millisecondes.
            let tolerance = if name.ends_with(".mka") || name.ends_with(".webm") { rate as i64 / 50 } else { 0 };
            if shift.abs() > tolerance {
                failures.push(format!("{name} {start} : décalage {shift}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
