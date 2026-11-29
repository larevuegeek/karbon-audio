use super::super::dst_frame_decoder::DstFrameDecoder;
use super::super::dst_test_encoder::{
    DstTestIndex, DstTestOptions, DstTestRandom, dst_test_file, dst_test_signal, encode_dst_frame, encode_dst_frame_or_plain,
};
use super::*;
use crate::decoder::md5::Md5;
use crate::source::format::dff::read_dff_dst_layout;
use crate::decoder::{DecoderOptions, open_audio_decoder_from};
#[cfg(feature = "transcode")]
use crate::transcoder::DsdPcmDecoder;
use std::io::Cursor;
use std::path::PathBuf;

const DSD64: u32 = 2_822_400;
const FRAME_BYTES: usize = 4704;

/// Variantes couvrant chaque chemin de l'en-tête et du décodage.
fn variants() -> Vec<DstTestOptions> {
    let base = DstTestOptions::default();
    vec![
        base,
        DstTestOptions { shared_filter: true, coding: None, half_probability: true, ..base },
        DstTestOptions { separate_ptables: true, coding: Some(0), order: 128, ptable_length: 64, ..base },
        DstTestOptions { coding: Some(2), order: 1, ptable_length: 1, ..base },
        DstTestOptions { order: 9, ptable_length: 7, half_probability: true, coding: Some(2), ..base },
        DstTestOptions { filter_segments: 4, ptable_segments: 8, ..base },
        DstTestOptions { filter_segments: 2, ptable_segments: 2, separate_ptables: true, shared_filter: true, ..base },
        DstTestOptions { filter_segments: 3, ptable_segments: 3, ..base },
        DstTestOptions { plain: true, ..base },
    ]
}

fn encode_file(planes: &[Vec<u8>], frame_bytes: usize, options: &[DstTestOptions], crc: bool, index: DstTestIndex) -> Vec<u8> {
    let frames = planes[0].len() / frame_bytes;
    let encoded: Vec<Vec<u8>> = (0..frames)
        .map(|frame| {
            let slice: Vec<Vec<u8>> = planes.iter().map(|plane| plane[frame * frame_bytes..(frame + 1) * frame_bytes].to_vec()).collect();
            encode_dst_frame(&slice, frame_bytes, &options[frame % options.len()])
        })
        .collect();
    let rate = (frame_bytes * 8 * 75) as u32;
    dst_test_file(rate, planes.len() as u16, &encoded, frames as u32, crc, index)
}

fn open(file: Vec<u8>) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(file)), DecoderOptions::default()).unwrap()
}

/// Tout le flux décodé, un vecteur par canal.
fn decode_all(decoder: &mut dyn AudioDecoder) -> io::Result<Vec<Vec<u8>>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block()? {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.dsd_plane(channel).unwrap());
        }
    }
    Ok(planes)
}

#[test]
fn decodes_every_coding_variant_bit_exactly() {
    for (channels, frame_bytes) in [(1, FRAME_BYTES), (2, FRAME_BYTES), (5, FRAME_BYTES), (6, FRAME_BYTES), (2, 2 * FRAME_BYTES)] {
        let options = variants();
        let planes = dst_test_signal(channels, frame_bytes * options.len(), channels as u64 * 77);
        let file = encode_file(&planes, frame_bytes, &options, false, DstTestIndex::None);
        let mut decoder = open(file);
        let spec = decoder.spec();
        assert_eq!(spec.format, SampleFormat::Dsd);
        assert_eq!(spec.sample_rate as usize, frame_bytes * 8 * 75);
        assert_eq!(decoder.total_frames(), Some((frame_bytes * 8 * options.len()) as u64));
        assert_eq!(decode_all(decoder.as_mut()).unwrap(), planes, "{channels} canaux, {frame_bytes} octets");
    }
}

#[test]
fn compresses_the_test_signal() {
    let planes = dst_test_signal(2, FRAME_BYTES, 5);
    let frame = encode_dst_frame(&planes, FRAME_BYTES, &DstTestOptions { order: 128, ..DstTestOptions::default() });
    // Le flux arithmétique est bien plus court que le DSD : la prédiction fonctionne.
    assert!(frame.len() < FRAME_BYTES * 2 / 2, "{} octets", frame.len());
}

#[test]
fn seeks_with_the_index_or_by_scanning_frames() {
    let options = [DstTestOptions::default(), DstTestOptions { plain: true, ..DstTestOptions::default() }];
    let frames = 6;
    let planes = dst_test_signal(2, FRAME_BYTES * frames, 3);
    let total = (FRAME_BYTES * frames * 8) as u64;
    let frame_bits = (FRAME_BYTES * 8) as u64;
    for index in [DstTestIndex::None, DstTestIndex::Chunk, DstTestIndex::Data] {
        for crc in [false, true] {
            let mut decoder = open(encode_file(&planes, FRAME_BYTES, &options, crc, index));
            for target in [3 * frame_bits + 801, 0, frame_bits - 8, 5 * frame_bits, 17, total - 8, frame_bits * 2] {
                assert_eq!(decoder.seek(target).unwrap(), target / 8 * 8);
                let block = decoder.next_block().unwrap().unwrap();
                let start = (target / 8) as usize;
                let expected = &planes[1][start..(start / FRAME_BYTES + 1) * FRAME_BYTES];
                assert_eq!(block.dsd_plane(1).unwrap(), expected, "{index:?} {crc} {target}");
            }
            // Au-delà de la fin : flux terminé.
            assert_eq!(decoder.seek(total + 1000).unwrap(), total);
            assert!(decoder.next_block().unwrap().is_none());
            // Retour au début après la fin.
            assert_eq!(decoder.seek(0).unwrap(), 0);
            assert_eq!(decode_all(decoder.as_mut()).unwrap(), planes);
        }
    }
}

#[test]
fn ends_cleanly_on_missing_truncated_or_extra_frames() {
    let planes = dst_test_signal(2, FRAME_BYTES * 3, 9);
    let options = [DstTestOptions::default()];
    let file = encode_file(&planes, FRAME_BYTES, &options, true, DstTestIndex::None);
    // FRTE annonce plus de trames que le fichier n'en contient (cas du corpus mutagen).
    let frames: Vec<Vec<u8>> = (0..3)
        .map(|frame| {
            let slice: Vec<Vec<u8>> = planes.iter().map(|plane| plane[frame * FRAME_BYTES..(frame + 1) * FRAME_BYTES].to_vec()).collect();
            encode_dst_frame(&slice, FRAME_BYTES, &options[0])
        })
        .collect();
    let mut decoder = open(dst_test_file(DSD64, 2, &frames, 10, false, DstTestIndex::None));
    assert_eq!(decode_all(decoder.as_mut()).unwrap(), planes);
    assert_eq!(decoder.seek(9 * FRAME_BYTES as u64 * 8).unwrap(), 3 * FRAME_BYTES as u64 * 8);
    assert!(decoder.next_block().unwrap().is_none());
    // FRTE annonce moins de trames : il fait foi.
    let mut decoder = open(dst_test_file(DSD64, 2, &frames, 2, true, DstTestIndex::Chunk));
    assert_eq!(decode_all(decoder.as_mut()).unwrap()[0], planes[0][..2 * FRAME_BYTES]);
    // Aucune trame.
    let mut decoder = open(dst_test_file(DSD64, 2, &[], 6, false, DstTestIndex::None));
    assert_eq!(decoder.total_frames(), Some(6 * FRAME_BYTES as u64 * 8));
    assert!(decoder.next_block().unwrap().is_none());
    // Fichier tronqué au milieu de la dernière trame : l'analyse le refuse ; le décodeur seul
    // rend les deux premières trames.
    for cut in [file.len() - 40, file.len() - 17] {
        let truncated = file[..cut].to_vec();
        assert!(open_audio_decoder_from(Box::new(Cursor::new(truncated.clone())), DecoderOptions::default()).is_err());
        let mut source = Cursor::new(truncated);
        let layout = read_dff_dst_layout(&mut source).unwrap();
        let mut decoder = DstDecoder::new(Box::new(source), layout).unwrap();
        let mut count = 0;
        while let Ok(Some(_)) = decoder.next_block() {
            count += 1;
        }
        assert_eq!(count, 2);
    }
}

#[test]
fn survives_corrupted_frames_and_files() {
    let options = variants();
    let planes = dst_test_signal(2, FRAME_BYTES * options.len(), 11);
    let file = encode_file(&planes, FRAME_BYTES, &options, true, DstTestIndex::Chunk);
    let mut random = DstTestRandom(0xC0FF_EE11);
    // Campagne plus longue : `DST_FUZZ_ROUNDS=<n>`.
    let rounds = std::env::var("DST_FUZZ_ROUNDS").ok().and_then(|value| value.parse().ok()).unwrap_or(300);
    for round in 0..rounds {
        let mut damaged = file.clone();
        let flips = 1 + random.next() as usize % 16;
        for _ in 0..flips {
            let position = random.next() as usize % damaged.len();
            damaged[position] ^= 1 << (random.next() % 8);
        }
        if round % 5 == 0 {
            damaged.truncate(random.next() as usize % damaged.len());
        }
        let Ok(mut decoder) = open_audio_decoder_from(Box::new(Cursor::new(damaged)), DecoderOptions::default()) else { continue };
        for step in 0..40 {
            if step % 13 == 12 {
                let _ = decoder.seek(random.next() % (FRAME_BYTES as u64 * 8 * 12));
            }
            match decoder.next_block() {
                Ok(Some(_)) | Err(_) => {}
                Ok(None) => break,
            }
        }
    }
    // Trames aléatoires ou tronquées, directement.
    for channels in [1, 2, 6] {
        let mut frames = DstFrameDecoder::new(channels, FRAME_BYTES).unwrap();
        let mut output = vec![vec![0u8; FRAME_BYTES]; channels];
        for length in [0, 1, 2, 5, 40, 300, 5000] {
            for _ in 0..20 {
                let mut frame: Vec<u8> = (0..length).map(|_| random.next() as u8).collect();
                if let Some(first) = frame.first_mut() {
                    *first |= 0x80;
                }
                let _ = frames.decode(&frame, &mut output);
            }
        }
        for options in variants() {
            let valid = encode_dst_frame(&dst_test_signal(channels, FRAME_BYTES, 1), FRAME_BYTES, &options);
            for cut in (0..valid.len().min(400)).step_by(7) {
                let _ = frames.decode(&valid[..cut], &mut output);
            }
            // Bits de l'en-tête (segmentation, affectation, tables) inversés un à un.
            for position in 1..(valid.len() * 8).min(600) {
                let mut damaged = valid.clone();
                damaged[position / 8] ^= 0x80 >> (position % 8);
                let _ = frames.decode(&damaged, &mut output);
            }
        }
    }
}

#[test]
fn rejects_unsupported_streams() {
    let frames = vec![encode_dst_frame(&dst_test_signal(7, FRAME_BYTES, 1), FRAME_BYTES, &DstTestOptions::default())];
    for (rate, channels) in [(DSD64, 7), (DSD64 + 8, 2), (1024 * 44_100 * 2, 2)] {
        let file = dst_test_file(rate, channels, &frames, 1, false, DstTestIndex::None);
        let error = open_audio_decoder_from(Box::new(Cursor::new(file)), DecoderOptions::default()).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported, "{rate} {channels}");
    }
}

#[cfg(feature = "transcode")]
#[test]
fn feeds_the_pcm_conversion_used_for_playback_and_transcoding() {
    let planes = dst_test_signal(2, FRAME_BYTES * 4, 21);
    let file = encode_file(&planes, FRAME_BYTES, &[DstTestOptions::default()], false, DstTestIndex::None);
    let mut pcm = DsdPcmDecoder::new(open(file), 176_400).unwrap();
    let mut frames = 0;
    let mut peak = 0.0f32;
    while let Some(block) = pcm.next_block().unwrap() {
        frames += block.frames;
        peak = block.float_plane(0).unwrap().iter().fold(peak, |peak, value| peak.max(value.abs()));
    }
    // 4 trames de 1/75 s à 176,4 kHz, à la latence du filtre près ; signal présent.
    assert!((frames as i64 - 4 * 2352).abs() < 200, "{frames}");
    assert!(peak > 0.1, "{peak}");
}

fn fate_sample() -> Option<Vec<u8>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files/fate/dst/dst-64fs44-2ch.dff");
    let data = std::fs::read(path).ok();
    if data.is_none() {
        eprintln!("corpus public absent : lancer tests/audio-corpus/fetch.ps1");
    }
    data
}

/// Échantillon FATE (DST réel, 10 trames). L'empreinte est celle du DSD dont la conversion
/// PCM par FFmpeg est identique, au bit près, à celle de son propre décodeur DST.
#[test]
fn decodes_the_fate_sample_like_ffmpeg() {
    let Some(data) = fate_sample() else { return };
    let mut decoder = open(data);
    assert_eq!(decoder.total_frames(), Some(10 * 37_632));
    let planes = decode_all(decoder.as_mut()).unwrap();
    assert_eq!(planes[0].len(), 10 * FRAME_BYTES);
    let mut md5 = Md5::new();
    for index in 0..planes[0].len() {
        md5.update(&[planes[0][index], planes[1][index]]);
    }
    let digest: String = md5.finish().iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(digest, FATE_DSD_MD5);
    // Déplacement par parcours des trames (pas d'index DSTI dans ce fichier).
    let target = 7 * 37_632 + 1001;
    assert_eq!(decoder.seek(target).unwrap(), target / 8 * 8);
    let block = decoder.next_block().unwrap().unwrap();
    assert_eq!(block.dsd_plane(0).unwrap(), &planes[0][(target / 8) as usize..8 * FRAME_BYTES]);
}

const FATE_DSD_MD5: &str = "c4bb66b6effeaa2af0c78e992be0dd0a";

/// Variantes relues par FFmpeg (qui n'accepte qu'un segment par canal).
fn single_segment_variants() -> Vec<DstTestOptions> {
    variants().into_iter().filter(|options| options.filter_segments == 1 && options.ptable_segments == 1).collect()
}

/// Musique réelle : DSD (DSF ou DFF) → DST par l'encodeur de test, variantes tournantes →
/// notre décodage doit rendre le DSD d'origine au bit près. Si `RUSTMUSIC_FFMPEG` est défini
/// (fonction `compare-symphonia`), le décodeur DST de FFmpeg relit aussi nos fichiers et sa
/// sortie doit être identique à la conversion par FFmpeg de notre DSD : nos trames sont
/// donc conformes pour un décodeur indépendant, et notre décodeur suit les mêmes règles.
#[test]
#[ignore = "fichiers réels : DST_SOURCES=<fichier;fichier> [DST_SECONDS=20] [DST_OUTPUT=dossier] [RUSTMUSIC_FFMPEG=ffmpeg.exe]"]
fn round_trips_real_dsd_through_dst() {
    let sources = std::env::var("DST_SOURCES").unwrap_or_default();
    let seconds: usize = std::env::var("DST_SECONDS").ok().and_then(|value| value.parse().ok()).unwrap_or(20);
    let output = std::env::var_os("DST_OUTPUT").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let mut options = single_segment_variants();
    // Diagnostic : une seule variante (`DST_VARIANT=<rang>`).
    if let Some(variant) = std::env::var("DST_VARIANT").ok().and_then(|value| value.parse::<usize>().ok()) {
        options = vec![options[variant % options.len()]];
    }
    for (number, source) in sources.split(';').filter(|source| !source.is_empty()).enumerate() {
        let mut original = crate::decoder::open_audio_decoder(source, DecoderOptions::default()).unwrap();
        let spec = original.spec();
        assert_eq!(spec.format, SampleFormat::Dsd, "{source}");
        let frame_bytes = (spec.sample_rate / 75 / 8) as usize;
        let wanted = seconds * 75 * frame_bytes;
        let mut planes = vec![Vec::with_capacity(wanted); usize::from(spec.channels)];
        while planes[0].len() < wanted {
            let Some(block) = original.next_block().unwrap() else { break };
            for (channel, plane) in planes.iter_mut().enumerate() {
                plane.extend_from_slice(block.dsd_plane(channel).unwrap());
            }
        }
        let frames = planes[0].len().min(wanted) / frame_bytes;
        for plane in &mut planes {
            plane.truncate(frames * frame_bytes);
        }
        let started = std::time::Instant::now();
        let encoded: Vec<Vec<u8>> = (0..frames)
            .map(|frame| {
                let slice: Vec<Vec<u8>> = planes.iter().map(|plane| plane[frame * frame_bytes..(frame + 1) * frame_bytes].to_vec()).collect();
                encode_dst_frame_or_plain(&slice, frame_bytes, &options[frame % options.len()])
            })
            .collect();
        let encoding = started.elapsed();
        let compressed: usize = encoded.iter().map(Vec::len).sum();
        let file = dst_test_file(spec.sample_rate, spec.channels, &encoded, frames as u32, number % 2 == 1, DstTestIndex::Chunk);
        let path = output.join(format!("rustmusic-dst-{number}.dff"));
        std::fs::write(&path, &file).unwrap();

        let mut decoder = open(file);
        let started = std::time::Instant::now();
        let mut blocks = 0;
        while decoder.next_block().unwrap().is_some() {
            blocks += 1;
        }
        let decoding = started.elapsed();
        decoder.seek(0).unwrap();
        assert_eq!(decode_all(decoder.as_mut()).unwrap(), planes, "{source}");
        let duration = frames as f64 / 75.0;
        eprintln!(
            "{source}\n    {} canaux, {} Hz, {frames} trames ({duration:.1} s), DST {:.1} % du DSD, encodage {encoding:.2?}, décodage {decoding:.2?} ({:.1}× temps réel, {blocks} blocs) → {}",
            spec.channels,
            spec.sample_rate,
            100.0 * compressed as f64 / (frames * frame_bytes * planes.len()) as f64,
            duration / decoding.as_secs_f64(),
            path.display()
        );

        #[cfg(feature = "compare-symphonia")]
        if let Some(ffmpeg) = std::env::var_os("RUSTMUSIC_FFMPEG") {
            let mut decoder = crate::decoder::open_audio_decoder(&path, DecoderOptions::default()).unwrap();
            let result = crate::analyser::compare_dsd_with_ffmpeg(std::path::Path::new(&ffmpeg), &path, decoder.as_mut());
            eprintln!(
                "    FFmpeg : {} échantillons PCM comparés, {} différents ({:?} / {:?})",
                result.theirs_frames, result.different, result.ours_error, result.theirs_error
            );
            assert!(result.ours_error.is_none() && result.theirs_error.is_none(), "{source}");
            assert_eq!(result.ours_frames, result.theirs_frames);
            assert_eq!(result.ours_frames, (frames * frame_bytes) as u64);
            assert_eq!(result.different, 0, "{source}");
        }
    }
}
