use super::ape_test_encoder::{TestApe, TestRandom, encode_ape, test_signal};
use super::*;
use crate::decoder::{AudioDecoder, DecoderOptions, SampleFormat, open_audio_decoder_from};
use std::io::{self, Cursor};

fn options(compression: u16, bits: u16, blocks_per_frame: u32, wide: bool) -> TestApe {
    TestApe { compression, bits, sample_rate: 44100, blocks_per_frame, wide }
}

fn signal(channels: usize, len: usize, bits: u16, seed: u64, level: f64) -> Vec<Vec<i32>> {
    (0..channels).map(|channel| test_signal(len, bits, seed + 31 * channel as u64, level)).collect()
}

fn open(file: &[u8]) -> io::Result<ApeDecoder> {
    ApeDecoder::from_source(Box::new(Cursor::new(file.to_vec())))
}

/// Décode tout ; la première erreur interrompt.
fn decode_all(file: &[u8]) -> io::Result<Vec<Vec<i32>>> {
    let mut decoder = open(file)?;
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block()? {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    Ok(planes)
}

/// Décode après `seek(target)`, au plus `limit` échantillons par canal.
fn decode_from(decoder: &mut ApeDecoder, target: u64, limit: usize) -> Vec<Vec<i32>> {
    assert_eq!(decoder.seek(target).unwrap(), target);
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while planes[0].len() < limit {
        let Some(block) = decoder.next_block().unwrap() else { break };
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    for plane in &mut planes {
        plane.truncate(limit);
    }
    planes
}

#[test]
fn round_trips_every_level_depth_and_layout() {
    for compression in [1000, 2000, 3000, 4000, 5000] {
        for bits in [8, 16, 24] {
            for channels in [1, 2] {
                let planes = signal(channels, 23_000, bits, 7, 0.9);
                let options = options(compression, bits, 9_000, bits > 16);
                let file = encode_ape(&options, &planes);
                let decoder = open(&file).unwrap();
                assert_eq!(decoder.spec().format, SampleFormat::Int { bits: bits as u8 });
                assert_eq!(decoder.total_frames(), Some(23_000));
                let decoded = decode_all(&file).unwrap_or_else(|error| panic!("{options:?} : {error}"));
                assert!(decoded == planes, "{options:?}, {channels} canaux");
            }
        }
    }
}

#[test]
fn finds_the_prediction_width_of_24_bit_files() {
    // Signal fort : la prédiction déborde de 32 bits, les deux arithmétiques divergent.
    for wide in [false, true] {
        for channels in [1, 2] {
            for compression in [2000, 4000] {
                let planes = signal(channels, 30_000, 24, 3, 1.0);
                let file = encode_ape(&options(compression, 24, 8_192, wide), &planes);
                assert!(decode_all(&file).unwrap() == planes, "large {wide}, {channels} canaux");
                // Le déplacement après détection du mode retombe sur les mêmes échantillons.
                let mut decoder = open(&file).unwrap();
                assert!(decode_from(&mut decoder, 0, 30_000) == planes);
                let tail = decode_from(&mut decoder, 20_000, 10_000);
                assert!(tail[0] == planes[0][20_000..]);
            }
        }
    }
}

#[test]
fn round_trips_32_bit_samples() {
    // Aucune référence externe (FFmpeg ne décode pas l'APE 32 bits) : cohérence seulement.
    let planes = signal(2, 12_000, 32, 5, 0.4);
    let file = encode_ape(&options(3000, 32, 5_000, true), &planes);
    assert!(decode_all(&file).unwrap() == planes);
}

#[test]
fn decodes_silent_and_pseudo_stereo_frames() {
    let len = 4_000;
    let mut left = test_signal(3 * len, 16, 9, 0.8);
    let mut right = test_signal(3 * len, 16, 10, 0.8);
    left[..len].fill(0);
    right[..len].fill(0);
    right[len..2 * len].copy_from_slice(&left[len..2 * len]);
    let planes = vec![left, right];
    for compression in [1000, 3000, 5000] {
        let file = encode_ape(&options(compression, 16, len as u32, false), &planes);
        assert!(decode_all(&file).unwrap() == planes);
    }
    let mono = vec![[vec![0; len], test_signal(len, 16, 2, 0.5)].concat()];
    let file = encode_ape(&options(2000, 16, len as u32, false), &mono);
    assert!(decode_all(&file).unwrap() == mono);
}

#[test]
fn seeking_matches_linear_decoding() {
    // Trames de 10 000 blocs, décodées par tranches de 4 608 : cibles en début, milieu et fin
    // de tranche et de trame.
    for (bits, wide) in [(16, false), (24, true)] {
        let planes = signal(2, 47_000, bits, 21, 0.9);
        let file = encode_ape(&options(4000, bits, 10_000, wide), &planes);
        let mut decoder = open(&file).unwrap();
        for target in [0u64, 1, 4_607, 4_608, 9_999, 10_000, 10_001, 23_456, 39_999, 46_999, 47_000, 50_000] {
            let expected = (target as usize).min(47_000);
            let decoded = decode_from(&mut decoder, target.min(47_000), 6_000);
            let end = (expected + 6_000).min(47_000);
            for channel in 0..2 {
                assert!(decoded[channel] == planes[channel][expected..end], "{bits} bits, cible {target}");
            }
        }
        // Retour au début : le contrôle MD5 reprend et réussit.
        assert!(decode_from(&mut decoder, 0, usize::MAX) == planes);
        assert!(decoder.next_block().unwrap().is_none());
    }
}

#[test]
fn opens_through_the_factory_and_skips_id3v2() {
    let planes = signal(2, 6_000, 16, 4, 0.7);
    let file = encode_ape(&options(2000, 16, 4_000, false), &planes);
    let mut tagged = b"ID3\x03\0\0\0\0\0\x14".to_vec();
    tagged.extend([0; 20]);
    tagged.extend(&file);
    for bytes in [file, tagged] {
        let mut decoder =
            open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
        assert_eq!(decoder.spec().channels, 2);
        let mut left = Vec::new();
        while let Some(block) = decoder.next_block().unwrap() {
            left.extend_from_slice(block.int_plane(0).unwrap());
        }
        assert!(left == planes[0]);
    }
}

#[test]
fn reports_a_bad_crc_then_continues() {
    let planes = signal(2, 30_000, 16, 8, 0.9);
    let mut file = encode_ape(&options(2000, 16, 10_000, false), &planes);
    // Premier mot de la deuxième trame (CRC enregistré), après l'en-tête et la table.
    let second = u32::from_le_bytes(file[80..84].try_into().unwrap()) as usize;
    let aligned = second - (second - (52 + 24 + 12)) % 4;
    file[aligned + 4] ^= 0x10;
    let mut decoder = open(&file).unwrap();
    let mut decoded = 0;
    let mut errors = 0;
    loop {
        match decoder.next_block() {
            Ok(Some(block)) => decoded += block.frames,
            Ok(None) => break,
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                errors += 1;
                assert!(errors < 10);
            }
        }
    }
    assert!(errors >= 1);
    assert!(decoded >= 20_000);
}

#[test]
fn detects_a_wrong_md5() {
    let planes = signal(1, 5_000, 16, 12, 0.5);
    let mut file = encode_ape(&options(1000, 16, 5_000, false), &planes);
    file[36] ^= 1;
    let error = decode_all(&file).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn rejects_malformed_headers() {
    let planes = signal(2, 3_000, 16, 13, 0.5);
    let file = encode_ape(&options(2000, 16, 1_000, false), &planes);
    let patch = |offset: usize, bytes: &[u8]| {
        let mut copy = file.clone();
        copy[offset..offset + bytes.len()].copy_from_slice(bytes);
        copy
    };
    let cases = [
        patch(4, &3790u16.to_le_bytes()),          // version trop ancienne
        patch(4, &4000u16.to_le_bytes()),          // version inconnue
        patch(52, &2500u16.to_le_bytes()),         // niveau de compression
        patch(52 + 4, &0u32.to_le_bytes()),        // blocs par trame
        patch(52 + 8, &5_000u32.to_le_bytes()),    // dernière trame trop longue
        patch(52 + 12, &0u32.to_le_bytes()),       // aucune trame
        patch(52 + 12, &1_000_000u32.to_le_bytes()), // table trop courte
        patch(52 + 16, &12u16.to_le_bytes()),      // résolution
        patch(52 + 18, &6u16.to_le_bytes()),       // canaux
        patch(52 + 20, &0u32.to_le_bytes()),       // fréquence
        patch(8, &20u32.to_le_bytes()),            // descripteur trop court
        file[..40].to_vec(),
        b"MAC ".to_vec(),
    ];
    for (index, case) in cases.iter().enumerate() {
        assert!(open(case).is_err(), "cas {index}");
    }
}

/// Décode jusqu'au bout en tolérant les erreurs ; ne doit jamais paniquer ni boucler.
fn decode_tolerantly(bytes: &[u8]) {
    let Ok(mut decoder) = open(bytes) else { return };
    let total = decoder.total_frames().unwrap_or(0);
    for _ in 0..10_000 {
        match decoder.next_block() {
            Ok(Some(block)) => assert!(block.frames > 0),
            Ok(None) => break,
            Err(_) => {}
        }
    }
    let _ = decoder.seek(total / 2);
    let _ = decoder.next_block();
}

#[test]
fn survives_truncated_and_corrupted_files() {
    let mut random = TestRandom(0x5EED);
    for (compression, bits) in [(1000, 8), (2000, 16), (3000, 24), (4000, 16), (5000, 16)] {
        let planes = signal(2, 9_000, bits, 17, 0.9);
        let file = encode_ape(&options(compression, bits, 4_000, bits == 24), &planes);
        // Troncatures : les blocs rendus sont toujours un préfixe exact.
        for cut in (0..file.len()).step_by(37) {
            let Ok(mut decoder) = open(&file[..cut]) else { continue };
            let mut left = Vec::new();
            for _ in 0..100 {
                match decoder.next_block() {
                    Ok(Some(block)) => left.extend_from_slice(block.int_plane(0).unwrap()),
                    _ => break,
                }
            }
            let first = left.iter().zip(&planes[0]).position(|(a, b)| a != b);
            assert!(left[..] == planes[0][..left.len()], "coupure à {cut} sur {}, {compression} {bits}, {} blocs, écart {first:?}", file.len(), left.len());
        }
        // Octets altérés au hasard, en-tête compris.
        for _ in 0..300 {
            let mut copy = file.clone();
            for _ in 0..1 + random.next() % 4 {
                let index = (random.next() % copy.len() as u64) as usize;
                copy[index] ^= 1 << (random.next() % 8);
            }
            decode_tolerantly(&copy);
        }
    }
}

#[test]
fn survives_random_headers_of_every_version() {
    let mut random = TestRandom(0xA9E);
    for _ in 0..3_000 {
        let mut bytes = vec![0u8; 256 + (random.next() % 2048) as usize];
        for byte in bytes.iter_mut() {
            *byte = random.next() as u8;
        }
        bytes[..4].copy_from_slice(b"MAC ");
        let version = 3800 + (random.next() % 200) as u16;
        bytes[4..6].copy_from_slice(&version.to_le_bytes());
        if random.next().is_multiple_of(2) {
            // Champs plausibles pour aller jusqu'au décodage des trames.
            let level = 1000 * (1 + random.next() % 5) as u16;
            if version >= 3980 {
                bytes[6..8].fill(0);
                bytes[8..24].copy_from_slice(&[52, 0, 0, 0, 24, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
                bytes[52..54].copy_from_slice(&level.to_le_bytes());
                bytes[56..60].copy_from_slice(&4096u32.to_le_bytes());
                bytes[60..64].copy_from_slice(&100u32.to_le_bytes());
                bytes[64..68].copy_from_slice(&2u32.to_le_bytes());
                bytes[68..72].copy_from_slice(&[16, 0, 2, 0]);
                bytes[72..76].copy_from_slice(&44100u32.to_le_bytes());
                bytes[76..80].copy_from_slice(&84u32.to_le_bytes());
                bytes[80..84].copy_from_slice(&(150 + random.next() as u32 % 100).to_le_bytes());
            } else {
                bytes[6..8].copy_from_slice(&level.to_le_bytes());
                bytes[8..10].copy_from_slice(&2u16.to_le_bytes());
                bytes[10..12].copy_from_slice(&(1 + random.next() as u16 % 2).to_le_bytes());
                bytes[12..16].copy_from_slice(&44100u32.to_le_bytes());
                bytes[16..24].fill(0);
                bytes[24..28].copy_from_slice(&2u32.to_le_bytes());
                bytes[28..32].copy_from_slice(&100u32.to_le_bytes());
                bytes[32..36].copy_from_slice(&48u32.to_le_bytes());
                bytes[36..40].copy_from_slice(&(100 + random.next() as u32 % 100).to_le_bytes());
            }
        }
        decode_tolerantly(&bytes);
    }
}


/// Avec `RUSTMUSIC_FFMPEG` (outil de test externe) : FFmpeg décode les fichiers de l'encodeur
/// de test à l'identique des échantillons d'origine, ce qui valide l'encodeur et, par lui,
/// les cas absents des fichiers réels (fast, 8 bits, mono, 24 bits en 32 ou 64 bits).
/// FFmpeg ne connaît pas la prédiction 64 bits en mono : ce cas n'est pas soumis.
#[test]
fn ffmpeg_decodes_test_files_identically() {
    let Some(ffmpeg) = std::env::var_os("RUSTMUSIC_FFMPEG") else { return };
    let folder = std::env::temp_dir().join(format!("rustmusic-ape-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("essai.ape");
    let mut cases = Vec::new();
    for compression in [1000, 2000, 3000, 4000, 5000] {
        for bits in [8, 16, 24] {
            for channels in [1, 2] {
                cases.push((compression, bits, channels, false));
            }
        }
        cases.push((compression, 24, 2, true));
    }
    for (compression, bits, channels, wide) in cases {
        let planes = signal(channels, 20_000, bits, 11, 0.99);
        std::fs::write(&path, encode_ape(&options(compression, bits, 8_000, wide), &planes)).unwrap();
        let output = std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(&path)
            .args(["-f", "s32le", "-"])
            .output()
            .unwrap();
        let theirs: Vec<i32> = output.stdout.as_chunks::<4>().0.iter().map(|&bytes| i32::from_le_bytes(bytes)).collect();
        let ours: Vec<i32> = (0..20_000).flat_map(|index| planes.iter().map(move |plane| plane[index] << (32 - bits))).collect();
        assert!(theirs == ours, "{compression} {bits} bits, {channels} canaux, large {wide}");
        assert!(decode_all(&std::fs::read(&path).unwrap()).unwrap() == planes);
    }
    let _ = std::fs::remove_dir_all(&folder);
}

/// Fichiers APE du corpus public, quand il est présent : décodage complet sans erreur.
#[test]
fn decodes_corpus_files_when_present() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files/taglib/tests/data");
    for (name, frames) in [("mac-399.ape", 156_556), ("mac-399-tagged.ape", 156_556), ("mac-399-id3v2.ape", 156_556)] {
        let Ok(bytes) = std::fs::read(folder.join(name)) else { continue };
        let decoded = decode_all(&bytes).unwrap_or_else(|error| panic!("{name} : {error}"));
        assert_eq!(decoded[0].len(), frames, "{name}");
    }
}

/// Diagnostic local : `APE_FILE=<fichier> APE_REF=<s32le de FFmpeg> cargo test --release
/// ape_debug_file -- --ignored --nocapture`.
#[test]
#[ignore]
fn ape_debug_file() {
    let path = std::env::var("APE_FILE").expect("APE_FILE");
    let data = std::fs::read(path).unwrap();
    let reference: Option<Vec<i32>> = std::env::var("APE_REF").ok().map(|path| {
        std::fs::read(path)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&bytes| i32::from_le_bytes(bytes))
            .collect()
    });
    let mut decoder = ApeDecoder::from_source(Box::new(Cursor::new(data))).unwrap();
    let spec = decoder.spec();
    let SampleFormat::Int { bits } = spec.format else { panic!() };
    let channels = usize::from(spec.channels);
    println!("{spec:?} total {:?}", decoder.total_frames());
    let mut index = 0usize;
    let mut blocks = 0;
    let mut reported = 0;
    loop {
        match decoder.next_block() {
            Ok(Some(block)) => {
                for frame in 0..block.frames {
                    for channel in 0..channels {
                        let ours = block.int_plane(channel).unwrap()[frame] << (32 - u32::from(bits));
                        if let Some(reference) = &reference {
                            let theirs = reference.get(index).copied();
                            if Some(ours) != theirs && reported < 10 {
                                println!(
                                    "écart bloc {blocks} échantillon {} canal {channel} : {ours} / {theirs:?}",
                                    index / channels
                                );
                                reported += 1;
                            }
                        }
                        index += 1;
                    }
                }
                blocks += 1;
            }
            Ok(None) => break,
            Err(error) => {
                println!("erreur après {} échantillons : {error}", index / channels);
                if error.kind() != std::io::ErrorKind::InvalidData {
                    break;
                }
            }
        }
    }
    println!("{} échantillons, référence {:?}", index / channels, reference.map(|r| r.len() / channels));
}

/// Mesure locale : `APE_BENCH=<fichier> cargo test --release ape_decode_speed -- --ignored --nocapture`.
#[test]
#[ignore]
fn ape_decode_speed() {
    use std::time::Instant;
    let path = std::env::var("APE_BENCH").expect("APE_BENCH");
    let data: std::sync::Arc<[u8]> = std::fs::read(path).unwrap().into();
    let mut best = f64::MAX;
    let mut frames = 0u64;
    let mut rate = 0;
    for _ in 0..3 {
        let started = Instant::now();
        let mut decoder = ApeDecoder::from_source(Box::new(Cursor::new(data.clone()))).unwrap();
        rate = decoder.spec().sample_rate;
        frames = 0;
        loop {
            match decoder.next_block() {
                Ok(Some(block)) => frames += block.frames as u64,
                Ok(None) => break,
                Err(_) => {}
            }
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    let seconds = frames as f64 / f64::from(rate);
    println!("{frames} trames, meilleur {:.2} ms, {:.0}x temps réel", best * 1e3, seconds / best);
}


/// Écrit des fichiers encodés et leurs échantillons attendus (s32le, alignés à gauche) pour
/// les comparer au décodage de FFmpeg : `APE_DUMP=<dossier> cargo test --release
/// ape_dump_test_files -- --ignored`.
#[test]
#[ignore]
fn ape_dump_test_files() {
    let folder = std::path::PathBuf::from(std::env::var("APE_DUMP").expect("APE_DUMP"));
    for compression in [1000u16, 2000, 3000, 4000, 5000] {
        for bits in [8u16, 16, 24] {
            for channels in [1usize, 2] {
                for wide in [false, true] {
                    if bits < 24 && wide {
                        continue;
                    }
                    let options = TestApe { compression, bits, sample_rate: 48000, blocks_per_frame: 20000, wide };
                    let planes: Vec<Vec<i32>> =
                        (0..channels).map(|c| test_signal(50000, bits, 11 + c as u64, 0.99)).collect();
                    let file = encode_ape(&options, &planes);
                    let name = format!("c{compression}-b{bits}-ch{channels}-{}", if wide { "wide" } else { "narrow" });
                    std::fs::write(folder.join(format!("{name}.ape")), &file).unwrap();
                    let expected: Vec<u8> = (0..planes[0].len())
                        .flat_map(|i| planes.iter().map(move |p| p[i] << (32 - bits)))
                        .flat_map(i32::to_le_bytes)
                        .collect();
                    std::fs::write(folder.join(format!("{name}.s32")), expected).unwrap();
                }
            }
        }
    }
}

/// Déplacements sur un fichier réel comparés au décodage linéaire :
/// `APE_FILE=<fichier> cargo test --release ape_seek_check -- --ignored --nocapture`.
#[test]
#[ignore]
fn ape_seek_check() {
    let path = std::env::var("APE_FILE").expect("APE_FILE");
    let bytes = std::fs::read(path).unwrap();
    let linear = {
        let mut decoder = open(&bytes).unwrap();
        let channels = usize::from(decoder.spec().channels);
        let mut planes = vec![Vec::new(); channels];
        loop {
            match decoder.next_block() {
                Ok(Some(block)) => {
                    for (channel, plane) in planes.iter_mut().enumerate() {
                        plane.extend_from_slice(block.int_plane(channel).unwrap());
                    }
                }
                Ok(None) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                Err(error) => panic!("{error}"),
            }
        }
        planes
    };
    let total = linear[0].len() as u64;
    let mut decoder = open(&bytes).unwrap();
    let mut random = TestRandom(0x5EEC);
    let mut targets: Vec<u64> = (0..25).map(|_| random.next() % total.max(1)).collect();
    targets.extend([0, total.saturating_sub(1), total]);
    for target in targets {
        assert_eq!(decoder.seek(target).unwrap(), target);
        let mut got = vec![Vec::new(); linear.len()];
        while got[0].len() < 5_000 {
            match decoder.next_block() {
                Ok(Some(block)) => {
                    for (channel, plane) in got.iter_mut().enumerate() {
                        plane.extend_from_slice(block.int_plane(channel).unwrap());
                    }
                }
                Ok(None) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                Err(error) => panic!("{error}"),
            }
        }
        let start = target as usize;
        let end = (start + 5_000).min(linear[0].len());
        for (channel, plane) in got.iter().enumerate() {
            let len = plane.len().min(end - start);
            assert!(plane[..len] == linear[channel][start..start + len] && len == end - start, "cible {target}");
        }
    }
    println!("{total} échantillons, déplacements exacts");
}
