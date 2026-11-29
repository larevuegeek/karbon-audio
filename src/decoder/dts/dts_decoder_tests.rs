use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use crate::decoder::{open_audio_decoder, open_audio_decoder_from};
use crate::source::codec::dts::{DtsPacking, pack_dts_stream};
use std::io::Cursor;

/// 5.1 à 48 kHz, 12 trames de 512 échantillons (encodeur DTS expérimental de FFmpeg, ADPCM
/// actif) : sinus de 440, 660, 880, 60 (LFE), 1100 et 1320 Hz d'amplitude 0,3 sur 0,12 s.
const FIXTURE: &[u8] = include_bytes!("dts_fixture_51.dts");
const FREQUENCIES: [f64; 6] = [440.0, 660.0, 880.0, 60.0, 1100.0, 1320.0];
/// Retard cumulé des bancs d'analyse et de synthèse.
const CODEC_DELAY: usize = 512;

fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<Vec<f32>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    planes
}

fn assert_same_planes(planes: &[Vec<f32>], reference: &[Vec<f32>]) {
    assert_eq!(planes.len(), reference.len());
    for (channel, (plane, expected)) in planes.iter().zip(reference).enumerate() {
        assert_eq!(plane.len(), expected.len(), "canal {channel}");
        let first = plane.iter().zip(expected).position(|(a, b)| a != b);
        assert_eq!(first, None, "canal {channel}");
    }
}

fn open_bytes(bytes: Vec<u8>) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap()
}

/// Flux 14 bits petit-boutiste (DTS-CD) rangé dans un WAVE PCM 16 bits stéréo, précédé de
/// `lead` octets de fin de trame précédente ; les trames de la fixture font 2012 octets.
fn dts_cd_wave(stream: &[u8], lead: usize) -> Vec<u8> {
    let mut data = vec![0x55; lead];
    // Chaque trame commence sur un mot du conteneur.
    for frame in stream.chunks(2012) {
        data.extend(pack_dts_stream(frame, DtsPacking::Le14));
    }
    let mut format = 1u16.to_le_bytes().to_vec();
    format.extend(2u16.to_le_bytes());
    format.extend(48_000u32.to_le_bytes());
    format.extend(192_000u32.to_le_bytes());
    format.extend(4u16.to_le_bytes());
    format.extend(16u16.to_le_bytes());
    let mut bytes = b"RIFF".to_vec();
    bytes.extend(((4 + 8 + format.len() + 8 + data.len()) as u32).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend((format.len() as u32).to_le_bytes());
    bytes.extend(format);
    bytes.extend(b"data");
    bytes.extend((data.len() as u32).to_le_bytes());
    bytes.extend(data);
    bytes
}

#[test]
fn decodes_the_51_fixture_close_to_its_source_sines() {
    let mut decoder = open_bytes(FIXTURE.to_vec());
    let spec = decoder.spec();
    assert_eq!(spec.sample_rate, 48_000);
    assert_eq!(spec.channels, 6);
    assert_eq!(spec.format, SampleFormat::Float);
    assert_eq!(decoder.total_frames(), Some(12 * 512));
    let planes = decode_all(&mut *decoder);
    assert!(planes.iter().all(|plane| plane.len() == 12 * 512));
    for (channel, frequency) in FREQUENCIES.iter().enumerate() {
        let mut signal = 0.0;
        let mut error = 0.0;
        for index in 0..4096 {
            let phase = 2.0 * std::f64::consts::PI * frequency * index as f64 / 48_000.0;
            let expected = 0.3 * phase.sin();
            let value = f64::from(planes[channel][CODEC_DELAY + index]);
            signal += expected * expected;
            error += (value - expected) * (value - expected);
        }
        let snr = 10.0 * (signal / error).log10();
        // Le LFE, filtré et décimé par 64, ne restitue le sinus de 60 Hz qu'approximativement.
        let minimum = if channel == 3 { 8.0 } else { 60.0 };
        assert!(snr > minimum, "canal {channel} : {snr:.1} dB");
    }
}

#[test]
fn probes_and_decodes_a_dts_cd_wave_like_the_raw_stream() {
    let raw = decode_all(&mut *open_bytes(FIXTURE.to_vec()));
    let wave = dts_cd_wave(FIXTURE, 1236);
    let analysis = read_audio_analysis_from(Cursor::new(&wave)).unwrap();
    assert_eq!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::Wave)
    );
    assert_eq!(analysis.codec, AudioCodec::Dts);
    let mut decoder = open_bytes(wave);
    assert_eq!(decoder.spec().channels, 6);
    assert_same_planes(&decode_all(&mut *decoder), &raw);
}

#[test]
fn reads_only_the_stream_of_a_dts_hd_container_within_its_announced_window() {
    let raw = decode_all(&mut *open_bytes(FIXTURE.to_vec()));
    let chunk = |name: &[u8; 8], payload: &[u8]| {
        let mut bytes = name.to_vec();
        bytes.extend((payload.len() as u64).to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    };
    // AUPR-HDR : 48 kHz, 12 trames de 512, 4000 échantillons d'origine, délai 700.
    let mut presentation = vec![0, 0, 1];
    presentation.extend(&48_000u32.to_be_bytes()[1..]);
    presentation.extend(12u32.to_be_bytes());
    presentation.extend(512u16.to_be_bytes());
    presentation.extend(&4000u64.to_be_bytes()[3..]);
    presentation.extend(0x000Fu16.to_be_bytes());
    presentation.extend(700u16.to_be_bytes());
    presentation.extend([0, 0, 0]);
    let mut file = chunk(b"DTSHDHDR", &[0; 16]);
    file.extend(chunk(b"AUPR-HDR", &presentation));
    file.extend(chunk(b"STRMDATA", FIXTURE));
    // Trame de « blackout » après les données : jamais décodée.
    file.extend(chunk(b"BLACKOUT", &FIXTURE[..2012]));
    let analysis = read_audio_analysis_from(Cursor::new(&file)).unwrap();
    assert_eq!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::Dts)
    );
    assert_eq!(analysis.codec, AudioCodec::Dts);
    let mut decoder = open_bytes(file.clone());
    assert_eq!(decoder.total_frames(), Some(4000));
    let trimmed = decode_all(&mut *decoder);
    for (plane, reference) in trimmed.iter().zip(&raw) {
        assert_eq!(plane[..], reference[700..4700]);
    }
    let options = DecoderOptions { gapless: false };
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(file)), options).unwrap();
    assert_same_planes(&decode_all(&mut *decoder), &raw);
}

#[test]
fn seeks_exactly_to_any_sample() {
    let wave = dts_cd_wave(FIXTURE, 0);
    let reference = decode_all(&mut *open_bytes(wave.clone()));
    let mut decoder = open_bytes(wave);
    for target in [5000u64, 0, 513, 3071, 6143, 2048, 1] {
        assert_eq!(decoder.seek(target).unwrap(), target);
        let block = decoder.next_block().unwrap().unwrap();
        let start = target as usize;
        for (channel, plane) in reference.iter().enumerate() {
            let values = block.float_plane(channel).unwrap();
            assert!(!values.is_empty());
            assert_eq!(values.len(), 512 - start % 512);
            // Amorçage : historique ADPCM, banc QMF et LFE reconstitués.
            for (offset, (&value, &expected)) in values.iter().zip(&plane[start..]).enumerate() {
                assert!(
                    (value - expected).abs() < 1e-6,
                    "cible {target}, canal {channel}, échantillon {offset} : {value} / {expected}"
                );
            }
        }
    }
    // Au-delà de la fin : plus rien à rendre.
    assert_eq!(decoder.seek(1_000_000).unwrap(), 12 * 512);
    assert!(decoder.next_block().unwrap().is_none());
}

#[test]
fn never_panics_on_corrupted_or_truncated_streams() {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..300 {
        let mut bytes = FIXTURE.to_vec();
        match round % 3 {
            0 => {
                for _ in 0..1 + random() % 40 {
                    let position = (random() % bytes.len() as u64) as usize;
                    bytes[position] ^= 1 << (random() % 8);
                }
            }
            1 => {
                let length = (random() % bytes.len() as u64) as usize;
                bytes.truncate(length.max(16));
            }
            _ => {
                // En-têtes valides, données aléatoires.
                for frame in bytes.chunks_mut(2012) {
                    for byte in frame.iter_mut().skip(16) {
                        *byte = random() as u8;
                    }
                }
            }
        }
        let Ok(mut decoder) =
            open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default())
        else {
            continue;
        };
        let channels = usize::from(decoder.spec().channels);
        while let Ok(Some(block)) = decoder.next_block() {
            for channel in 0..channels {
                let plane = block.float_plane(channel).unwrap();
                assert!(plane.iter().all(|value| value.is_finite()));
            }
        }
        let _ = decoder.seek(random() % 10_000);
        while let Ok(Some(_)) = decoder.next_block() {}
    }
}

#[test]
fn rejects_streams_without_core_frames() {
    let source = Box::new(Cursor::new(vec![0u8; 50_000]));
    let error = DtsDecoder::from_range(source, 0, 50_000).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}

/// Outil de mise au point : `DTS_DUMP_IN` décodé en f32 entrelacé dans `DTS_DUMP_OUT`.
#[test]
#[ignore]
fn dump_decoded_samples() {
    let (Some(input), Some(output)) = (
        std::env::var_os("DTS_DUMP_IN"),
        std::env::var_os("DTS_DUMP_OUT"),
    ) else {
        return;
    };
    let mut decoder = open_audio_decoder(input, Default::default()).unwrap();
    let channels = usize::from(decoder.spec().channels);
    let mut bytes = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        // Flottants f32le, ou entiers s32le alignés à gauche (sortie XLL).
        for frame in 0..block.frames {
            for channel in 0..channels {
                match (
                    block.float_plane(channel),
                    block.int_plane(channel),
                    block.spec.format,
                ) {
                    (Some(plane), _, _) => bytes.extend(plane[frame].to_le_bytes()),
                    (_, Some(plane), SampleFormat::Int { bits }) => {
                        bytes.extend((plane[frame] << (32 - u32::from(bits))).to_le_bytes())
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
    std::fs::write(output, bytes).unwrap();
}

/// Outil de mesure : temps de décodage de `DTS_BENCH_IN` chargé en mémoire (meilleur de 8).
#[test]
#[ignore]
fn bench_decode() {
    let Some(input) = std::env::var_os("DTS_BENCH_IN") else {
        return;
    };
    let data = std::fs::read(input).unwrap();
    let mut best = std::time::Duration::MAX;
    let mut frames = 0;
    let mut rate = 1;
    for _ in 0..8 {
        let mut decoder = open_bytes(data.clone());
        rate = decoder.spec().sample_rate;
        let started = std::time::Instant::now();
        frames = 0;
        while let Some(block) = decoder.next_block().unwrap() {
            frames += block.frames;
        }
        best = best.min(started.elapsed());
    }
    eprintln!(
        "{frames} échantillons en {best:.2?} ({:.0}× temps réel)",
        frames as f64 / f64::from(rate) / best.as_secs_f64()
    );
}

/// Outil de mesure : écart maximal après déplacement dans `DTS_BENCH_IN`, cible par cible.
#[test]
#[ignore]
fn measure_seek_error() {
    let Some(input) = std::env::var_os("DTS_BENCH_IN") else {
        return;
    };
    // Sortie entière (XLL) : égalité exacte exigée ; flottante : écart maximal.
    let as_f64 = |block: &AudioBlock, channel: usize| -> Vec<f64> {
        match (block.float_plane(channel), block.int_plane(channel)) {
            (Some(plane), _) => plane.iter().map(|&v| f64::from(v)).collect(),
            (_, Some(plane)) => plane.iter().map(|&v| f64::from(v)).collect(),
            _ => Vec::new(),
        }
    };
    let data = std::fs::read(input).unwrap();
    let mut linear = open_bytes(data.clone());
    let channels = usize::from(linear.spec().channels);
    let mut reference = vec![Vec::new(); channels];
    while let Some(block) = linear.next_block().unwrap() {
        for (channel, plane) in reference.iter_mut().enumerate() {
            plane.extend(as_f64(&block, channel));
        }
    }
    let length = reference[0].len() as u64;
    let mut decoder = open_bytes(data);
    for target in [
        0u64,
        1,
        511,
        4095,
        100_000,
        1_000_003,
        3_000_000,
        7_777_777,
        length.saturating_sub(700),
    ] {
        if target >= length {
            continue;
        }
        decoder.seek(target).unwrap();
        let mut worst = 0.0f64;
        let mut position = target as usize;
        for _ in 0..4 {
            let Some(block) = decoder.next_block().unwrap() else {
                break;
            };
            for (channel, plane) in reference.iter().enumerate() {
                for (value, &expected) in as_f64(&block, channel).iter().zip(&plane[position..]) {
                    worst = worst.max((value - expected).abs());
                }
            }
            position += block.frames;
        }
        eprintln!("cible {target} : écart maximal {worst:e}");
    }
}

/// Outil de mise au point : trames de `DTS_BENCH_IN` (WAVE) refusées, avec leur erreur.
#[test]
#[ignore]
fn list_rejected_frames() {
    let Some(input) = std::env::var_os("DTS_BENCH_IN") else {
        return;
    };
    let mut file = std::fs::File::open(input).unwrap();
    let layout = crate::source::format::wave::read_wave_layout(&mut file).unwrap();
    let end = layout.data_offset + layout.data_len;
    let (mut stream, _) = DtsStream::open(Box::new(file), layout.data_offset, end).unwrap();
    let mut frame = super::super::dts_frame::FrameDecoder::new();
    let mut index = 0;
    let mut previous = 0;
    while let Some(mark) = stream.next_frame(true).unwrap() {
        if let Err(error) = frame.decode(stream.frame_data()) {
            eprintln!("trame {index} à {} : {error}", mark.offset);
        }
        if index > 0 && mark.offset - previous != 4096 {
            eprintln!("écart {} avant la trame {index}", mark.offset - previous);
        }
        previous = mark.offset;
        index += 1;
    }
    eprintln!("{index} trames, fin des données {end}, dernière à {previous}");
}

mod lossless {
    use super::*;
    use crate::decoder::dts::dts_test_streams::{FRAME_SAMPLES, XllSpec, dts_hd_file};

    fn decode_int(decoder: &mut dyn AudioDecoder) -> Vec<Vec<i32>> {
        let channels = usize::from(decoder.spec().channels);
        let mut planes = vec![Vec::new(); channels];
        while let Some(block) = decoder.next_block().unwrap() {
            for (channel, plane) in planes.iter_mut().enumerate() {
                plane.extend_from_slice(block.int_plane(channel).unwrap());
            }
        }
        planes
    }

    const SPECS: [XllSpec; 3] = [
        XllSpec {
            bits: 16,
            fixed_order: [0, 0],
            decorrelation: 0,
            frames: 6,
        },
        XllSpec {
            bits: 16,
            fixed_order: [1, 2],
            decorrelation: 4,
            frames: 6,
        },
        XllSpec {
            bits: 24,
            fixed_order: [2, 1],
            decorrelation: -3,
            frames: 5,
        },
    ];

    #[test]
    fn decodes_lossless_streams_without_core_bit_for_bit() {
        for spec in SPECS {
            let (bytes, signal) = dts_hd_file(&spec);
            let mut decoder = open_bytes(bytes);
            let format = decoder.spec();
            assert_eq!(
                format.format,
                SampleFormat::Int {
                    bits: if spec.bits > 16 { 24 } else { 16 }
                }
            );
            assert_eq!((format.sample_rate, format.channels), (48_000, 2));
            let planes = decode_int(&mut *decoder);
            assert_eq!(planes[0], signal[0], "{spec:?}");
            assert_eq!(planes[1], signal[1], "{spec:?}");
            assert_eq!(
                decoder.total_frames(),
                Some((FRAME_SAMPLES * spec.frames) as u64)
            );
        }
    }

    #[test]
    fn seeks_exactly_in_a_lossless_stream() {
        let (bytes, signal) = dts_hd_file(&SPECS[1]);
        let mut decoder = open_bytes(bytes);
        for target in [0u64, 1, 511, 512, 1300, 2047, 2560] {
            assert_eq!(decoder.seek(target).unwrap(), target);
            let block = decoder.next_block().unwrap().unwrap();
            let start = target as usize;
            assert_eq!(
                block.int_plane(0).unwrap()[..16.min(block.frames)],
                signal[0][start..start + 16.min(block.frames)]
            );
            assert_eq!(block.int_plane(1).unwrap()[0], signal[1][start]);
        }
    }

    #[test]
    fn never_panics_on_corrupted_lossless_streams() {
        let (bytes, _) = dts_hd_file(&SPECS[2]);
        let mut seed = 0x2545_F491u32;
        for round in 0..300 {
            let mut corrupted = bytes.clone();
            for _ in 0..1 + round % 8 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = 40 + seed as usize % (corrupted.len() - 40);
                corrupted[at] ^= (seed >> 24) as u8 | 1;
            }
            if round % 5 == 0 {
                corrupted.truncate(40 + seed as usize % (corrupted.len() - 40));
            }
            let Ok(mut decoder) = open_audio_decoder_from(
                Box::new(Cursor::new(corrupted)),
                DecoderOptions::default(),
            ) else {
                continue;
            };
            let mut blocks = 0;
            while let Ok(Some(_)) = decoder.next_block() {
                blocks += 1;
                if blocks > 100 {
                    break;
                }
            }
            let _ = decoder.seek(700);
            let _ = decoder.next_block();
        }
    }
}

#[test]
fn probes_and_decodes_a_raw_lossless_stream_without_core() {
    use crate::decoder::dts::dts_test_streams::{XllSpec, dts_hd_file};
    let spec = XllSpec {
        bits: 24,
        fixed_order: [1, 1],
        decorrelation: 0,
        frames: 4,
    };
    let (container, signal) = dts_hd_file(&spec);
    // Flux brut : le contenu du chunk STRMDATA seul.
    let start = container.windows(8).position(|w| w == b"STRMDATA").unwrap() + 16;
    let raw = container[start..].to_vec();
    let analysis = read_audio_analysis_from(Box::new(Cursor::new(raw.clone()))).unwrap();
    assert_eq!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::Dts)
    );
    assert_eq!(analysis.codec, AudioCodec::Dts);
    let mut decoder = open_bytes(raw);
    let mut left = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        left.extend_from_slice(block.int_plane(0).unwrap());
    }
    assert_eq!(left, signal[0]);
}

/// Altérations aléatoires des fichiers de `DTS_FUZZ_DIR` (DTS-HD réels) : aucune panique.
#[test]
#[ignore]
fn fuzz_directory() {
    let Some(directory) = std::env::var_os("DTS_FUZZ_DIR") else {
        return;
    };
    let rounds: usize = std::env::var("DTS_FUZZ_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let mut seed = 0x9E37_79B9u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let data = std::fs::read(&path).unwrap();
        let data = &data[..data.len().min(256 * 1024)];
        for round in 0..rounds {
            let mut corrupted = data.to_vec();
            for _ in 0..1 + round % 16 {
                let at = next() as usize % corrupted.len();
                corrupted[at] = next() as u8;
            }
            if round % 3 == 0 {
                corrupted.truncate(next() as usize % corrupted.len() + 1);
            }
            if let Ok(mut decoder) =
                open_audio_decoder_from(Box::new(Cursor::new(corrupted)), DecoderOptions::default())
            {
                let mut blocks = 0;
                while let Ok(Some(_)) = decoder.next_block() {
                    blocks += 1;
                    if blocks > 400 {
                        break;
                    }
                }
                let _ = decoder.seek(u64::from(next() % 100_000));
                let _ = decoder.next_block();
            }
        }
        eprintln!("{} : {rounds} altérations", path.display());
    }
}
