use super::*;
use crate::decoder::{DecoderOptions, open_audio_decoder};
use crate::resampler::AudioResampler;
use crate::transcoder::DsdToPcm;

const DSD64: u32 = 2_822_400;

/// Source DSD en mémoire, octets MSB-first par canal, lue par blocs de 4096 octets.
struct MemoryDsd {
    planes: Vec<Vec<u8>>,
    rate: u32,
    position: usize,
    block: Vec<Vec<u8>>,
}

impl MemoryDsd {
    fn boxed(planes: Vec<Vec<u8>>, rate: u32) -> Box<dyn AudioDecoder> {
        let block = vec![Vec::new(); planes.len()];
        Box::new(Self { planes, rate, position: 0, block })
    }
}

impl AudioDecoder for MemoryDsd {
    fn spec(&self) -> AudioSpec {
        AudioSpec { sample_rate: self.rate, channels: self.planes.len() as u16, format: SampleFormat::Dsd }
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.planes[0].len() as u64 * 8)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        let end = (self.position + 4096).min(self.planes[0].len());
        if end == self.position {
            return Ok(None);
        }
        for (block, plane) in self.block.iter_mut().zip(&self.planes) {
            block.clear();
            block.extend_from_slice(&plane[self.position..end]);
        }
        let frames = (end - self.position) * 8;
        self.position = end;
        Ok(Some(AudioBlock { spec: self.spec(), frames, planes: AudioPlanes::Dsd(&self.block) }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        self.position = ((frame / 8) as usize).min(self.planes[0].len());
        Ok(self.position as u64 * 8)
    }
}

/// `bytes` octets d'un niveau constant, modulés.
pub(crate) fn constant(level: f64, bytes: usize, seed: u32) -> Vec<u8> {
    let (numerator, denominator) = design_ntf();
    let mut modulator = SigmaDelta::new(&numerator, &denominator, seed);
    (0..bytes).map(|_| (0..8).fold(0u8, |byte, bit| if modulator.step(level) { byte | 0x80 >> bit } else { byte })).collect()
}

/// Tout le DSD rendu, un plan par canal.
fn drain(decoder: &mut dyn AudioDecoder) -> Vec<Vec<u8>> {
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.dsd_plane(channel).unwrap());
        }
    }
    planes
}

/// DSD → PCM à 88,2 kHz (filtre de conversion puis rééchantillonneur).
fn to_pcm(plane: &[u8], rate: u32) -> Vec<f32> {
    let mut converter = DsdToPcm::new(rate, 1).unwrap();
    let mut intermediate = vec![Vec::new()];
    converter.process(&[plane], &mut intermediate);
    let mut resampler = AudioResampler::with_quality(converter.output_rate(), 88_200, 1, ResamplerQuality::High);
    let mut pcm = vec![Vec::new()];
    resampler.process(&[&intermediate[0]], &mut pcm);
    resampler.flush(&mut pcm);
    pcm.remove(0)
}

fn mean(samples: &[f32]) -> f64 {
    samples.iter().map(|&sample| f64::from(sample)).sum::<f64>() / samples.len() as f64
}

#[test]
fn ntf_respects_the_stability_limit() {
    let (numerator, denominator) = design_ntf();
    assert_eq!(numerator[0], 1.0);
    assert!((denominator[0] - 1.0).abs() < 1e-9, "dénominateur unitaire");
    assert!((gain_at_nyquist(&numerator, &denominator) - NTF_MAX_GAIN).abs() < 1e-3);
}

#[test]
fn a_constant_level_comes_back_as_its_bit_density() {
    for level in [0.0, 0.25, -0.4, 0.5] {
        let bytes = constant(level, 25_000, 7);
        let density = bytes.iter().map(|byte| byte.count_ones() as f64).sum::<f64>() / (bytes.len() * 8) as f64;
        assert!((density * 2.0 - 1.0 - level).abs() < 2e-3, "niveau {level} rendu {}", density * 2.0 - 1.0);
    }
}

#[test]
fn a_loud_sine_stays_stable_and_decodes_back() {
    // Sinus 1 kHz à 0 dB SACD (0,5), modulé en DSD64 puis reconverti en PCM.
    let (numerator, denominator) = design_ntf();
    let mut modulator = SigmaDelta::new(&numerator, &denominator, 3);
    let samples = DSD64 as usize;
    let mut bytes = Vec::with_capacity(samples / 8);
    let mut byte = 0u8;
    for index in 0..samples {
        let value = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * index as f64 / f64::from(DSD64)).sin();
        if modulator.step(value) {
            byte |= 0x80 >> (index % 8);
        }
        if index % 8 == 7 {
            bytes.push(byte);
            byte = 0;
        }
    }
    let pcm = to_pcm(&bytes, DSD64);
    // Bande audible seulement (le DSD repousse son bruit au-delà de 20 kHz) : DFT sur une
    // fenêtre de Hann, raies de 50 Hz.
    let window: Vec<f64> = pcm[4000..4000 + 88_200 / 50 * 20].iter().map(|&value| f64::from(value)).collect();
    let length = window.len() as f64;
    let power = |frequency: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (k, value) in window.iter().enumerate() {
            let hann = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * k as f64 / length).cos();
            let phase = 2.0 * std::f64::consts::PI * frequency * k as f64 / 88_200.0;
            re += value * hann * phase.cos();
            im -= value * hann * phase.sin();
        }
        re * re + im * im
    };
    let signal: f64 = [950.0, 1000.0, 1050.0].into_iter().map(power).sum();
    let noise: f64 = (1..=400).map(|index| f64::from(index) * 50.0).filter(|frequency| (frequency - 1000.0).abs() > 150.0).map(power).sum();
    let snr = 10.0 * (signal / noise).log10();
    assert!(snr > 100.0, "rapport signal/bruit 20 Hz-20 kHz : {snr:.1} dB");
}

/// Six canaux de niveaux constants : la stéréo recodée garde le mélange BS.775.
pub(crate) fn levels_51() -> [f64; 6] {
    [0.30, -0.20, 0.10, 0.50, 0.20, -0.30]
}

pub(crate) fn expected_mix(levels: [f64; 6]) -> (f64, f64) {
    let k = std::f64::consts::FRAC_1_SQRT_2;
    let norm = 1.0 + 2.0 * k;
    ((levels[0] + k * levels[2] + k * levels[4]) / norm, (levels[1] + k * levels[2] + k * levels[5]) / norm)
}

fn source_51(rate: u32, seconds: f64) -> Box<dyn AudioDecoder> {
    let bytes = (f64::from(rate) * seconds / 8.0) as usize;
    let planes = levels_51().iter().enumerate().map(|(channel, &level)| constant(level, bytes, channel as u32 + 11)).collect();
    MemoryDsd::boxed(planes, rate)
}

#[test]
fn surround_dsd_comes_back_as_its_stereo_mix_in_dsd() {
    for rate in [DSD64, 2 * DSD64] {
        let mut remodulator = DsdStereoRemodulator::new(source_51(rate, 1.0)).unwrap();
        assert_eq!(remodulator.spec(), AudioSpec { sample_rate: rate, channels: 2, format: SampleFormat::Dsd });
        let total = remodulator.total_frames().unwrap();
        let planes = drain(&mut remodulator);
        assert_eq!(planes[0].len(), planes[1].len());
        let produced = planes[0].len() as u64 * 8;
        assert!(produced.abs_diff(total) <= 64 * 16, "{produced} bits rendus pour {total} annoncés");
        let (left, right) = expected_mix(levels_51());
        for (plane, expected) in planes.iter().zip([left, right]) {
            let pcm = to_pcm(plane, rate);
            let level = mean(&pcm[pcm.len() / 4..pcm.len() * 3 / 4]);
            assert!((level - expected).abs() < 2e-3, "DSD{} : {level} au lieu de {expected}", rate / 44_100);
        }
    }
}

#[test]
fn seeking_restarts_the_modulators_cleanly() {
    let mut remodulator = DsdStereoRemodulator::new(source_51(DSD64, 2.0)).unwrap();
    let _ = drain(&mut remodulator);
    let wanted = u64::from(DSD64);
    let reached = remodulator.seek(wanted).unwrap();
    assert!(reached <= wanted && wanted - reached < 64 * 16, "atteint {reached} pour {wanted}");
    let planes = drain(&mut remodulator);
    let produced = planes[0].len() as u64 * 8;
    assert!(produced.abs_diff(u64::from(DSD64)) < 4096 * 8, "{produced} bits après le déplacement");
    let (left, _) = expected_mix(levels_51());
    let pcm = to_pcm(&planes[0], DSD64);
    let level = mean(&pcm[pcm.len() / 4..pcm.len() * 3 / 4]);
    assert!((level - left).abs() < 2e-3, "{level} au lieu de {left}");
}

#[test]
fn stereo_or_pcm_sources_are_refused() {
    let stereo = MemoryDsd::boxed(vec![vec![0x69; 4096]; 2], DSD64);
    assert_eq!(DsdStereoRemodulator::new(stereo).err().map(|error| error.kind()), Some(io::ErrorKind::InvalidInput));
}

/// DSF de `planes` (octets MSB-first par canal), type de canaux 5.1 pour six canaux.
pub(crate) fn write_dsf(path: &std::path::Path, rate: u32, planes: &[Vec<u8>]) {
    const BLOCK: usize = 4096;
    let channels = planes.len();
    let bytes = planes[0].len();
    let blocks = bytes.div_ceil(BLOCK);
    let data_len = blocks * BLOCK * channels;
    let channel_type = match channels {
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 => 7,
        _ => 2,
    };
    let mut file = b"DSD ".to_vec();
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&((28 + 52 + 12 + data_len) as u64).to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&52u64.to_le_bytes());
    for value in [1u32, 0, channel_type, channels as u32, rate, 1] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&((bytes * 8) as u64).to_le_bytes());
    file.extend_from_slice(&(BLOCK as u32).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&((12 + data_len) as u64).to_le_bytes());
    // DSF : octets LSB-first, blocs de 4096 octets canal par canal ; fin complétée de silence
    for block in 0..blocks {
        for plane in planes {
            let start = block * BLOCK;
            let end = (start + BLOCK).min(bytes);
            file.extend(plane[start..end].iter().map(|byte| byte.reverse_bits()));
            file.extend(std::iter::repeat_n(0x69u8.reverse_bits(), BLOCK - (end - start)));
        }
    }
    std::fs::write(path, file).unwrap();
}

#[test]
fn a_written_51_dsf_reads_back_and_remodulates() {
    let directory = std::env::temp_dir().join(format!("karbon-remodulator-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("surround.dsf");
    let planes: Vec<Vec<u8>> = levels_51().iter().enumerate().map(|(channel, &level)| constant(level, 70_000, channel as u32 + 3)).collect();
    write_dsf(&path, DSD64, &planes);
    let decoder = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
    assert_eq!(decoder.spec(), AudioSpec { sample_rate: DSD64, channels: 6, format: SampleFormat::Dsd });
    let mut remodulator = DsdStereoRemodulator::new(decoder).unwrap();
    let stereo = drain(&mut remodulator);
    let (left, right) = expected_mix(levels_51());
    for (plane, expected) in stereo.iter().zip([left, right]) {
        let pcm = to_pcm(plane, DSD64);
        let level = mean(&pcm[pcm.len() / 4..pcm.len() * 3 / 4]);
        assert!((level - expected).abs() < 2e-3, "{level} au lieu de {expected}");
    }
    let _ = std::fs::remove_dir_all(&directory);
}

/// Vitesse du recodage, en version optimisée :
/// `cargo test --release --lib remodulation_speed -- --ignored --nocapture`.
#[test]
#[ignore]
fn remodulation_speed() {
    for (rate, name) in [(DSD64, "DSD64"), (4 * DSD64, "DSD256")] {
        let seconds = 10.0;
        let bytes = (f64::from(rate) * seconds / 8.0) as usize;
        let mut seed = 1u32;
        let planes: Vec<Vec<u8>> = (0..6)
            .map(|_| {
                (0..bytes)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (seed >> 24) as u8
                    })
                    .collect()
            })
            .collect();
        let mut pcm = DsdPcmDecoder::with_quality(MemoryDsd::boxed(planes.clone(), rate), 176_400, ResamplerQuality::High).unwrap();
        let started = std::time::Instant::now();
        while pcm.next_block().unwrap().is_some() {}
        eprintln!("{name} : conversion PCM seule en {:.2} s", started.elapsed().as_secs_f64());
        let mut remodulator = DsdStereoRemodulator::new(MemoryDsd::boxed(planes, rate)).unwrap();
        let started = std::time::Instant::now();
        while remodulator.next_block().unwrap().is_some() {}
        let elapsed = started.elapsed().as_secs_f64();
        eprintln!("{name} 5.1 → stéréo : {seconds} s de musique en {elapsed:.2} s ({:.1} × le temps réel)", seconds / elapsed);
    }
}

/// DSF 5.1 d'essai d'écoute (DSD64, 24 s) : chaque canal seul 3 s avec sa note (gauche,
/// droite, centre, LFE, arrière gauche, arrière droit), puis les six ensemble.
/// `KARBON_DSF_51_OUT=chemin.dsf cargo test --release --lib listening_51_dsf -- --ignored`.
#[test]
#[ignore]
fn listening_51_dsf() {
    let path = std::env::var("KARBON_DSF_51_OUT").expect("KARBON_DSF_51_OUT");
    let rate = f64::from(DSD64);
    let notes = [440.0, 660.0, 550.0, 55.0, 880.0, 990.0];
    let solo = 3.0;
    let seconds = solo * 6.0 + 6.0;
    let samples = (rate * seconds) as usize / 8 * 8;
    let (numerator, denominator) = design_ntf();
    let planes: Vec<Vec<u8>> = (0..6)
        .map(|channel| {
            let mut modulator = SigmaDelta::new(&numerator, &denominator, channel as u32 + 1);
            let mut plane = Vec::with_capacity(samples / 8);
            let mut byte = 0u8;
            for index in 0..samples {
                let time = index as f64 / rate;
                let slot = (time / solo) as usize;
                let alone = slot == channel;
                let together = time >= solo * 6.0;
                // Notes en bips de 0,4 s, fondus de 20 ms : pas de clic
                let within = time % 0.5;
                let envelope = if within < 0.4 { (within / 0.02).min(1.0).min((0.4 - within) / 0.02) } else { 0.0 };
                let level = if alone || together { 0.25 * envelope } else { 0.0 };
                let value = level * (2.0 * std::f64::consts::PI * notes[channel] * time).sin();
                if modulator.step(value) {
                    byte |= 0x80 >> (index % 8);
                }
                if index % 8 == 7 {
                    plane.push(byte);
                    byte = 0;
                }
            }
            plane
        })
        .collect();
    write_dsf(std::path::Path::new(&path), DSD64, &planes);
    eprintln!("écrit : {path} ({seconds} s, 5.1, DSD64)");
}

/// Un vrai SACD multicanal (DSF, chemin dans `KARBON_DSD_MULTICHANNEL`) : la stéréo recodée,
/// reconvertie en PCM, doit retrouver le mélange direct en PCM.
#[test]
#[ignore]
fn remodulated_stereo_matches_the_direct_mix() {
    let path = std::env::var("KARBON_DSD_MULTICHANNEL").expect("KARBON_DSD_MULTICHANNEL");
    let start = |decoder: &mut Box<dyn AudioDecoder>| {
        let at = u64::from(decoder.spec().sample_rate) * 60;
        decoder.seek(at).unwrap();
    };
    let seconds = 6;
    let mut direct = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
    start(&mut direct);
    let channels = usize::from(direct.spec().channels);
    let mut reference = crate::dsp::DownmixedDecoder::new(Box::new(DsdPcmDecoder::with_quality(direct, 88_200, ResamplerQuality::High).unwrap()), 2).unwrap();
    let mut expected: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
    while expected[0].len() < 88_200 * seconds {
        let block = reference.next_block().unwrap().unwrap();
        let AudioPlanes::Float(planes) = block.planes else { panic!() };
        for (out, plane) in expected.iter_mut().zip(planes) {
            out.extend_from_slice(&plane[..block.frames]);
        }
    }

    let mut source = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
    start(&mut source);
    let rate = source.spec().sample_rate;
    let mut remodulator = DsdStereoRemodulator::new(source).unwrap();
    let started = std::time::Instant::now();
    let mut dsd: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    while dsd[0].len() * 8 < rate as usize * (seconds + 1) {
        let block = remodulator.next_block().unwrap().unwrap();
        for (channel, out) in dsd.iter_mut().enumerate() {
            out.extend_from_slice(block.dsd_plane(channel).unwrap());
        }
    }
    eprintln!("recodage de {channels} canaux : {} s de musique en {:.2} s", seconds + 1, started.elapsed().as_secs_f64());
    let got = [to_pcm(&dsd[0], rate), to_pcm(&dsd[1], rate)];

    // Meilleur alignement (les filtres ajoutent un retard).
    let frames = expected[0].len().min(got[0].len());
    let mut best = (f64::MAX, 0usize, 0.0);
    for delay in 0..400usize {
        let (mut error, mut signal) = (0.0f64, 0.0f64);
        for frame in 2000..frames - 400 {
            for channel in 0..2 {
                let want = f64::from(expected[channel][frame]);
                error += (f64::from(got[channel][frame + delay]) - want).powi(2);
                signal += want.powi(2);
            }
        }
        if error < best.0 {
            best = (error, delay, signal);
        }
    }
    let snr = 10.0 * (best.2 / best.0).log10();
    eprintln!("écart recodé / mélange direct : {snr:.1} dB (retard {} échantillons)", best.1);
    assert!(snr > 40.0);
}
