use super::super::mpeg_audio_frame_decoder::MpegFrameDecoder;
use super::*;
use crate::decoder::AudioDecoder;
use std::io::Cursor;
use std::path::PathBuf;

/// MPEG-1 layer III, 128 kbit/s, 44,1 kHz, stéréo, trame silencieuse de 417 octets.
fn silent_frame() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    frame
}

/// Trame Info avec extension LAME (CRC juste) annonçant `frames` trames.
fn info_frame(frames: u32, delay: u32, padding: u32) -> Vec<u8> {
    let mut frame = silent_frame();
    let mut tag = b"Info".to_vec();
    tag.extend_from_slice(&1u32.to_be_bytes());
    tag.extend_from_slice(&frames.to_be_bytes());
    tag.extend_from_slice(b"LAME3.100");
    tag.extend_from_slice(&[0; 12]);
    let trim = (delay << 12) | padding;
    tag.extend_from_slice(&[(trim >> 16) as u8, (trim >> 8) as u8, trim as u8]);
    tag.extend_from_slice(&[0; 10]);
    frame[36..36 + tag.len()].copy_from_slice(&tag);
    let crc_position = 36 + tag.len();
    let crc = crate::source::format::mpeg_audio::crc16_arc(&frame[..crc_position]);
    frame[crc_position..crc_position + 2].copy_from_slice(&crc.to_be_bytes());
    frame
}

fn decode_all(decoder: &mut MpegAudioDecoder) -> Vec<Vec<f32>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    planes
}

#[test]
fn removes_encoder_delay_and_padding_in_gapless_mode_only() {
    let mut bytes = info_frame(10, 576, 1000);
    for _ in 0..10 {
        bytes.extend_from_slice(&silent_frame());
    }
    let open = |gapless| {
        MpegAudioDecoder::from_source(
            Box::new(Cursor::new(bytes.clone())),
            DecoderOptions { gapless },
        )
        .unwrap()
    };
    let mut gapless = open(true);
    let expected = 10 * 1152 - (576 + 529) - (1000 - 529);
    assert_eq!(gapless.total_frames(), Some(expected as u64));
    let planes = decode_all(&mut gapless);
    assert_eq!(planes.len(), 2);
    assert_eq!(planes[0].len(), expected);
    assert!(planes[0].iter().all(|&value| value == 0.0));
    // Mode brut : toutes les trames audio, sans la trame Info.
    let mut raw = open(false);
    assert_eq!(raw.total_frames(), Some(10 * 1152));
    assert_eq!(decode_all(&mut raw)[0].len(), 10 * 1152);
}

#[test]
fn never_panics_on_corrupted_frames() {
    let mut state = 12345u32;
    let mut bytes = Vec::new();
    for index in 0..60 {
        let mut frame = silent_frame();
        // Information annexe et données aléatoires : big_values, tables, réservoir…
        for byte in &mut frame[4..] {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            *byte = (state >> 16) as u8;
        }
        if index % 7 == 3 {
            frame[3] = 0x40 | (index as u8 & 0x30); // Stéréo jointe, extensions variées.
        }
        bytes.extend_from_slice(&frame);
    }
    for gapless in [false, true] {
        let mut decoder = MpegAudioDecoder::from_source(
            Box::new(Cursor::new(bytes.clone())),
            DecoderOptions { gapless },
        )
        .unwrap();
        let planes = decode_all(&mut decoder);
        assert!(planes[0].iter().all(|value| value.is_finite()));
        decoder.seek(20_000).unwrap();
        decode_all(&mut decoder);
    }
}

#[test]
fn never_panics_on_random_streams_of_every_layer_and_version() {
    let mut state = 987_654_321u32;
    let mut random = move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state >> 8
    };
    for layer_bits in [3u32, 2, 1] {
        for version_bits in [3u32, 2, 0] {
            let mut bytes = Vec::new();
            for _ in 0..80 {
                // En-tête valide tiré au hasard (débit, fréquence, mode, CRC), données aléatoires.
                let word = 0xFFE0_0000
                    | (version_bits << 19)
                    | (layer_bits << 17)
                    | (random() & 1) << 16
                    | (1 + random() % 14) << 12
                    | (random() % 3) << 10
                    | (random() & 1) << 9
                    | (random() & 0xFF);
                let Some(header) = FrameHeader::parse(word) else {
                    continue;
                };
                bytes.extend_from_slice(&word.to_be_bytes());
                bytes.extend((4..header.frame_len).map(|_| random() as u8));
            }
            if bytes.is_empty() {
                continue;
            }
            for gapless in [false, true] {
                let Ok(mut decoder) = MpegAudioDecoder::from_source(
                    Box::new(Cursor::new(bytes.clone())),
                    DecoderOptions { gapless },
                ) else {
                    continue;
                };
                let planes = decode_all(&mut decoder);
                assert!(planes.iter().flatten().all(|value| value.is_finite()));
                decoder.seek(5_000).unwrap();
                decode_all(&mut decoder);
                decoder.seek(0).unwrap();
                decode_all(&mut decoder);
            }
        }
    }
}

/// Fichiers du corpus public (tests/audio-corpus) : MPEG-1 avec blocs courts, MPEG-2 et
/// MPEG-2.5, LAME avec trame Info.
fn corpus_files() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files");
    [
        "fate/mp3-conformance/compl.bit",
        "mutagen/tests/data/silence-44-s.mp3",
        "mutagen/tests/data/silence-44-s-mpeg2.mp3",
        "mutagen/tests/data/silence-44-s-mpeg25.mp3",
        "taglib/tests/data/lame_vbr.mp3",
        "mutagen/tests/data/vbri.mp3",
    ]
    .iter()
    .map(|path| root.join(path))
    .filter(|path| path.is_file())
    .collect()
}

#[test]
fn seeks_exactly_to_any_sample() {
    let files = corpus_files();
    if files.is_empty() {
        eprintln!("corpus public absent : lancer tests/audio-corpus/fetch.ps1");
        return;
    }
    for path in files {
        for gapless in [false, true] {
            let options = DecoderOptions { gapless };
            let linear = decode_all(&mut MpegAudioDecoder::open(&path, options).unwrap());
            let total = linear[0].len() as u64;
            let mut decoder = MpegAudioDecoder::open(&path, options).unwrap();
            // La fenêtre gapless ne dépasse jamais la durée annoncée ; elle l'atteint sauf pour une
            // fixture tronquée (lame_vbr.mp3 : 4 Kio d'un long fichier) ou un en-tête VBRI comptant
            // sa propre trame.
            if let Some(announced) = decoder.total_frames().filter(|_| gapless) {
                assert!(announced >= total, "{}", path.display());
                if path.ends_with("silence-44-s.mp3") {
                    assert_eq!(announced, total);
                }
            }
            // Cibles variées, dans le désordre (retours en arrière compris), puis au-delà de la fin.
            let targets = [
                total / 2 + 1,
                0,
                1,
                575,
                1152 + 17,
                total / 3,
                total.saturating_sub(100),
                3 * 1152 - 1,
                total,
                total + 5000,
            ];
            for target in targets {
                let position = decoder.seek(target).unwrap();
                assert_eq!(
                    position,
                    target.min(total),
                    "{} : seek({target})",
                    path.display()
                );
                let mut checked = 0usize;
                while checked < 5000 {
                    let Some(block) = decoder.next_block().unwrap() else {
                        break;
                    };
                    for (channel, plane) in linear.iter().enumerate() {
                        let start = position as usize + checked;
                        let expected = &plane[start..start + block.frames];
                        assert!(
                            block.float_plane(channel).unwrap() == expected,
                            "{} : écart après seek({target}), gapless {gapless}, canal {channel}",
                            path.display()
                        );
                    }
                    checked += block.frames;
                }
                assert_eq!(
                    checked as u64,
                    (total - position).min(checked as u64),
                    "{}",
                    path.display()
                );
                if position >= total {
                    assert!(decoder.next_block().unwrap().is_none());
                }
            }
        }
    }
}

/// Mesure de vitesse : `MPEG_BENCH_FILE=chemin cargo test --release profile_decoding -- --ignored --nocapture`.
#[test]
#[ignore]
fn profile_decoding() {
    let Ok(path) = std::env::var("MPEG_BENCH_FILE") else {
        return;
    };
    let bytes = std::fs::read(&path).unwrap();
    let mut best = std::time::Duration::MAX;
    let mut total = 0u64;
    for _ in 0..9 {
        let started = std::time::Instant::now();
        let mut decoder = MpegAudioDecoder::from_source(
            Box::new(std::io::Cursor::new(bytes.clone())),
            DecoderOptions::default(),
        )
        .unwrap();
        total = 0;
        while let Some(block) = decoder.next_block().unwrap() {
            total += block.frames as u64;
        }
        best = best.min(started.elapsed());
    }
    let channels = 2.0;
    println!(
        "{total} échantillons, meilleur passage {best:?} : {:.2} ns par échantillon et canal",
        best.as_nanos() as f64 / (total as f64 * channels)
    );
}

/// Même mesure avec Symphonia, pour comparaison.
#[cfg(feature = "compare-symphonia")]
#[test]
#[ignore]
fn profile_symphonia() {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    let Ok(path) = std::env::var("MPEG_BENCH_FILE") else {
        return;
    };
    let bytes = std::fs::read(&path).unwrap();
    let mut best = std::time::Duration::MAX;
    let mut total = 0u64;
    for _ in 0..9 {
        let started = std::time::Instant::now();
        let source = MediaSourceStream::new(
            Box::new(std::io::Cursor::new(bytes.clone())),
            Default::default(),
        );
        let mut format = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .unwrap();
        let track = format.default_track(TrackType::Audio).unwrap();
        let parameters = track
            .codec_params
            .as_ref()
            .unwrap()
            .audio()
            .unwrap()
            .clone();
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&parameters, &AudioDecoderOptions::default().gapless(true))
            .unwrap();
        total = 0;
        while let Ok(Some(packet)) = format.next_packet() {
            if let Ok(buffer) = decoder.decode(&packet) {
                total += buffer.frames() as u64;
            }
        }
        best = best.min(started.elapsed());
    }
    println!(
        "Symphonia : {total} échantillons, meilleur passage {best:?} : {:.2} ns par échantillon et canal",
        best.as_nanos() as f64 / (total as f64 * 2.0)
    );
}

/// Conformité ISO : `MPEG_CONFORMANCE_DIR` contient les flux `<nom>.mp3` et
/// `MPEG_CONFORMANCE_REF` les sorties de référence `<nom>.pcm` (16 bits petit-boutiste,
/// entrelacées, décodage brut). Affiche le rapport signal/écart de chaque flux.
#[test]
#[ignore]
fn conformance_against_reference_pcm() {
    let (Ok(streams), Ok(references)) = (
        std::env::var("MPEG_CONFORMANCE_DIR"),
        std::env::var("MPEG_CONFORMANCE_REF"),
    ) else {
        return;
    };
    let mut names: Vec<_> = std::fs::read_dir(&references)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    names.sort();
    for reference in names {
        let stem = reference.file_stem().unwrap().to_string_lossy().to_string();
        let stream = std::path::Path::new(&streams).join(format!("{stem}.mp3"));
        let expected: Vec<f64> = std::fs::read(&reference)
            .unwrap()
            .chunks_exact(2)
            .map(|pair| f64::from(i16::from_le_bytes([pair[0], pair[1]])) / 32768.0)
            .collect();
        let mut decoder = match MpegAudioDecoder::open(&stream, DecoderOptions { gapless: false }) {
            Ok(decoder) => decoder,
            Err(error) => {
                println!("{stem} : ouverture impossible ({error})");
                continue;
            }
        };
        let channels = usize::from(decoder.spec().channels);
        let mut ours = Vec::new();
        while let Some(block) = decoder.next_block().unwrap() {
            for frame in 0..block.frames {
                for channel in 0..channels {
                    ours.push(f64::from(
                        block.float_plane(channel).unwrap()[frame].clamp(-1.0, 32767.0 / 32768.0),
                    ));
                }
            }
        }
        let count = ours.len().min(expected.len());
        let (mut signal, mut error) = (0f64, 0f64);
        for (a, b) in ours[..count].iter().zip(&expected[..count]) {
            signal += b * b;
            error += (a - b) * (a - b);
        }
        println!(
            "{stem} : {} / {} valeurs, SNR {:.1} dB",
            ours.len(),
            expected.len(),
            10.0 * (signal / error.max(1e-30)).log10()
        );
    }
}

/// Diagnostic : `MPEG_DUMP_IN=flux MPEG_DUMP_OUT=sortie.f32` écrit le décodage brut entrelacé.
#[test]
#[ignore]
fn dump_raw_decoding() {
    let (Ok(input), Ok(output)) = (
        std::env::var("MPEG_DUMP_IN"),
        std::env::var("MPEG_DUMP_OUT"),
    ) else {
        return;
    };
    let gapless = std::env::var("MPEG_DUMP_GAPLESS").is_ok();
    let mut decoder = MpegAudioDecoder::open(&input, DecoderOptions { gapless }).unwrap();
    let channels = usize::from(decoder.spec().channels);
    let mut bytes = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        for frame in 0..block.frames {
            for channel in 0..channels {
                bytes.extend_from_slice(&block.float_plane(channel).unwrap()[frame].to_le_bytes());
            }
        }
    }
    std::fs::write(output, bytes).unwrap();
}

/// Diagnostic : même sortie brute par Symphonia (`MPEG_DUMP_IN`, `MPEG_DUMP_OUT`), avec la
/// liste des paquets en erreur sur la sortie standard.
#[cfg(feature = "compare-symphonia")]
#[test]
#[ignore]
fn dump_symphonia_decoding() {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    let (Ok(input), Ok(output)) = (
        std::env::var("MPEG_DUMP_IN"),
        std::env::var("MPEG_DUMP_OUT"),
    ) else {
        return;
    };
    let gapless = std::env::var("MPEG_DUMP_GAPLESS").is_ok();
    let source = MediaSourceStream::new(
        Box::new(std::fs::File::open(&input).unwrap()),
        Default::default(),
    );
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .unwrap();
    let track = format.default_track(TrackType::Audio).unwrap();
    let parameters = track
        .codec_params
        .as_ref()
        .unwrap()
        .audio()
        .unwrap()
        .clone();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(
            &parameters,
            &AudioDecoderOptions::default().gapless(gapless),
        )
        .unwrap();
    let mut samples: Vec<f32> = Vec::new();
    let mut bytes = Vec::new();
    let mut index = 0;
    while let Ok(Some(packet)) = format.next_packet() {
        match decoder.decode(&packet) {
            Ok(buffer) => {
                buffer.copy_to_vec_interleaved(&mut samples);
                for value in &samples {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
            }
            Err(error) => println!("paquet {index} : {error}"),
        }
        index += 1;
    }
    std::fs::write(output, bytes).unwrap();
}

/// Diagnostic : trames refusées par notre décodeur (`MPEG_DUMP_IN`).
#[test]
#[ignore]
fn list_frame_errors() {
    let Ok(input) = std::env::var("MPEG_DUMP_IN") else {
        return;
    };
    let mut reader = MpegAudioReader::open(Box::new(std::fs::File::open(&input).unwrap())).unwrap();
    let first = reader.next_frame().unwrap().unwrap();
    let mut decoder = MpegFrameDecoder::new(&first.header);
    let audio = reader.audio_offset();
    reader.reposition(audio).unwrap();
    let mut index = 0;
    while let Some(frame) = reader.next_frame().unwrap() {
        let header = frame.header;
        let data = reader.frame_data(&frame).to_vec();
        let range = std::env::var("MPEG_DUMP_RANGE").ok().and_then(|text| {
            let (low, high) = text.split_once('-')?;
            Some(low.parse::<usize>().ok()?..high.parse::<usize>().ok()?)
        });
        let result = decoder.decode_frame(&data, &header);
        if range.as_ref().is_some_and(|range| range.contains(&index)) {
            println!(
                "trame {index} à {} : {:?} {header:?} {:02x?}",
                frame.offset,
                result.as_ref().err(),
                &data[..40.min(data.len())]
            );
        } else if let Err(error) = result {
            println!("trame {index} à {} : {error} ({header:?})", frame.offset);
        }
        index += 1;
    }
}

/// Source en mémoire qui compte les octets lus.
struct CountingSource {
    inner: Cursor<Vec<u8>>,
    read: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl std::io::Read for CountingSource {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read.fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(count)
    }
}

impl std::io::Seek for CountingSource {
    fn seek(&mut self, position: std::io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

fn counting(bytes: Vec<u8>) -> (Box<dyn ReadSeek>, std::sync::Arc<std::sync::atomic::AtomicU64>) {
    let read = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    (Box::new(CountingSource { inner: Cursor::new(bytes), read: std::sync::Arc::clone(&read) }), read)
}

/// MPEG-1 layer III 320 kbit/s silencieuse (1 044 octets).
fn loud_frame() -> Vec<u8> {
    let mut frame = vec![0u8; 1044];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x00]);
    frame
}

/// Trame Xing annonçant `frames` trames et sa table.
fn xing_frame(frames: u32, toc: &[u8; 100]) -> Vec<u8> {
    let mut frame = silent_frame();
    let mut tag = b"Xing".to_vec();
    tag.extend_from_slice(&5u32.to_be_bytes());
    tag.extend_from_slice(&frames.to_be_bytes());
    tag.extend_from_slice(toc);
    frame[36..36 + tag.len()].copy_from_slice(&tag);
    frame
}

fn remaining_frames(decoder: &mut MpegAudioDecoder) -> u64 {
    let mut count = 0u64;
    while let Some(block) = decoder.next_block().unwrap() {
        count += block.frames as u64;
    }
    count
}

#[test]
fn toc_mapping_round_trips() {
    let mut toc = [0u8; 100];
    for (index, value) in toc.iter_mut().enumerate() {
        *value = (index * 2 + index * index / 180) as u8;
    }
    for percent in [0.0, 3.5, 25.0, 50.25, 99.9] {
        let back = toc_percent(&toc, toc_fraction(&toc, percent));
        assert!((back - percent).abs() < 0.6, "{percent} → {back}");
    }
}

/// MPEG-1 layer III 128 kbit/s à 48 kHz : 384 octets exactement, sans remplissage.
fn frame_48k() -> Vec<u8> {
    let mut frame = vec![0u8; 384];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x94, 0x00]);
    frame
}

#[test]
fn a_far_seek_jumps_instead_of_reading_everything() {
    let frames = 6_000u64;
    let bytes: Vec<u8> = (0..frames).flat_map(|_| frame_48k()).collect();
    let size = bytes.len() as u64;
    let (source, read) = counting(bytes);
    let mut decoder = MpegAudioDecoder::from_source(source, DecoderOptions::default()).unwrap();
    let target = 5_500 * 1152 + 300;
    read.store(0, std::sync::atomic::Ordering::Relaxed);
    let reached = decoder.seek_near(target).unwrap();
    assert!(read.load(std::sync::atomic::Ordering::Relaxed) < size / 10, "{} octets lus", read.load(std::sync::atomic::Ordering::Relaxed));
    assert!(reached.abs_diff(target) <= 3 * 1152, "{reached} au lieu de {target}");
    assert_eq!(reached + remaining_frames(&mut decoder), frames * 1152);
    // Retour près du début : exact, depuis l'index.
    assert_eq!(decoder.seek_near(1152 * 10 + 7).unwrap(), 1152 * 10 + 7);
    assert_eq!(remaining_frames(&mut decoder), frames * 1152 - (1152 * 10 + 7));
}

#[test]
fn a_far_seek_follows_the_xing_table_of_a_variable_bitrate_file() {
    // Première moitié à 320 kbit/s, seconde à 128 : la moitié du temps est à 71 % des octets.
    let frames = 4_000usize;
    let sizes: Vec<usize> = (0..frames).map(|index| if index < frames / 2 { 1044 } else { 417 }).collect();
    let total: usize = sizes.iter().sum();
    let mut toc = [0u8; 100];
    for (percent, value) in toc.iter_mut().enumerate() {
        let before: usize = sizes[..percent * frames / 100].iter().sum();
        *value = (before * 256 / total) as u8;
    }
    let mut bytes = xing_frame(frames as u32, &toc);
    for index in 0..frames {
        bytes.extend(if index < frames / 2 { loud_frame() } else { silent_frame() });
    }
    let mut decoder = MpegAudioDecoder::from_source(Box::new(Cursor::new(bytes)), DecoderOptions { gapless: false }).unwrap();
    for target in [3_000 * 1152u64, 2_100 * 1152, 3_900 * 1152] {
        let reached = decoder.seek_near(target).unwrap();
        assert!(reached.abs_diff(target) <= 30 * 1152, "{} trames d'écart", reached.abs_diff(target) / 1152);
    }
    // Position estimée : position et reste ne diffèrent du réel que de l'erreur d'estimation.
    let reached = decoder.seek_near(3_000 * 1152).unwrap();
    let end = reached + remaining_frames(&mut decoder);
    assert!(end.abs_diff(frames as u64 * 1152) <= 30 * 1152, "{end}");
}

/// Débit constant (« Info ») : le saut ne dépend pas de la table, trop grossière sur un long fichier.
#[test]
fn a_far_seek_in_a_constant_file_ignores_the_rough_table() {
    let frames = 6_000usize;
    let mut toc = [0u8; 100];
    for (percent, value) in toc.iter_mut().enumerate() {
        *value = (percent * 256 / 100) as u8;
    }
    let mut bytes = xing_frame(frames as u32, &toc);
    bytes[36..40].copy_from_slice(b"Info");
    bytes.extend((0..frames).flat_map(|_| silent_frame()));
    let mut decoder = MpegAudioDecoder::from_source(Box::new(Cursor::new(bytes)), DecoderOptions { gapless: false }).unwrap();
    for percent in [51, 67, 93] {
        let reached = decoder.seek_near(frames as u64 * 1152 * percent / 100).unwrap();
        let end = reached + remaining_frames(&mut decoder);
        assert!(end.abs_diff(frames as u64 * 1152) <= 3 * 1152, "{end}");
    }
}

#[test]
fn a_near_seek_stays_exact() {
    let bytes: Vec<u8> = (0..3_000).flat_map(|_| silent_frame()).collect();
    let mut decoder = MpegAudioDecoder::from_source(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    for target in [1152 * 1_500 + 11, 5, 1152 * 1_999] {
        assert_eq!(decoder.seek_near(target).unwrap(), target);
    }
}
