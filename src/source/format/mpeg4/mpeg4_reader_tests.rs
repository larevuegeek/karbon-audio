use super::mpeg4_test_file::*;
use super::mpeg4_track::parse_smpb;
use super::*;
use std::io::{self, Cursor};
#[cfg(feature = "compare-symphonia")]
use std::path::PathBuf;

const COOKIE: [u8; 24] = [
    0, 0, 16, 0, 0, 16, 40, 10, 14, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xAC, 0x44,
];
const ASC: [u8; 2] = [0x12, 0x10];

/// Paquets factices de 1 à 15 octets (compatibles stz2 sur 4 bits), durées variées.
fn test_track(entry: Vec<u8>, count: usize) -> TestTrack {
    let packets = (0..count)
        .map(|index| {
            (0..1 + index % 15)
                .map(|byte| (index * 7 + byte) as u8)
                .collect()
        })
        .collect();
    let durations = (0..count)
        .map(|index| {
            if index + 1 == count {
                333
            } else if index % 10 < 7 {
                1024
            } else {
                2048
            }
        })
        .collect();
    TestTrack {
        entry,
        timescale: 44_100,
        packets,
        durations,
        edit: None,
    }
}

fn open(bytes: Vec<u8>) -> io::Result<Mpeg4Reader> {
    Mpeg4Reader::open(Box::new(Cursor::new(bytes)))
}

fn read_all(reader: &mut Mpeg4Reader) -> Vec<(u32, u64, u32, Vec<u8>)> {
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push((
            packet.index,
            packet.time,
            packet.duration,
            packet.data.to_vec(),
        ));
    }
    packets
}

fn expected(track: &TestTrack) -> Vec<(u32, u64, u32, Vec<u8>)> {
    let mut time = 0;
    track
        .packets
        .iter()
        .zip(&track.durations)
        .enumerate()
        .map(|(index, (packet, &duration))| {
            let entry = (index as u32, time, duration, packet.clone());
            time += u64::from(duration);
            entry
        })
        .collect()
}

fn layouts() -> Vec<TestLayout> {
    let base = TestLayout::default;
    vec![
        base(),
        TestLayout {
            moov_last: true,
            ..base()
        },
        TestLayout {
            large_boxes: true,
            ..base()
        },
        TestLayout {
            large_boxes: true,
            moov_last: true,
            co64: true,
            ..base()
        },
        TestLayout {
            stz2: Some(4),
            ..base()
        },
        TestLayout {
            stz2: Some(8),
            ..base()
        },
        TestLayout {
            stz2: Some(16),
            chunk_gap: 5,
            ..base()
        },
        TestLayout {
            chunk_sizes: vec![1],
            ..base()
        },
        TestLayout {
            chunk_sizes: vec![1000],
            ..base()
        },
        TestLayout {
            chunk_sizes: vec![2, 7, 1],
            chunk_gap: 3,
            ..base()
        },
        TestLayout {
            video_first: true,
            ..base()
        },
        TestLayout {
            fragment_packets: 4,
            ..base()
        },
        TestLayout {
            fragment_packets: 1,
            moov_last: true,
            ..base()
        },
    ]
}

#[test]
fn reads_packets_in_every_layout() {
    for entry in [alac_entry(&COOKIE, 2, 44_100), aac_entry(&ASC, 2, 44_100)] {
        let track = test_track(entry, 47);
        for layout in layouts() {
            let mut reader = open(build_file(&track, &layout)).unwrap();
            assert_eq!(reader.packet_count(), 47, "{layout:?}");
            assert_eq!(read_all(&mut reader), expected(&track), "{layout:?}");
            assert!(reader.next_packet().unwrap().is_none());
        }
    }
}

#[test]
fn reads_codec_configuration() {
    let alac = open(build_file(
        &test_track(alac_entry(&COOKIE, 2, 44_100), 3),
        &TestLayout::default(),
    ))
    .unwrap();
    let track = alac.track();
    assert_eq!(
        track.codec,
        Mpeg4Codec::Alac {
            cookie: COOKIE.to_vec()
        }
    );
    assert_eq!(
        (track.id, track.timescale, track.sample_rate, track.channels),
        (1, 44_100, 44_100, 2)
    );
    let aac = open(build_file(
        &test_track(aac_entry(&ASC, 1, 22_050), 3),
        &TestLayout {
            video_first: true,
            ..TestLayout::default()
        },
    ))
    .unwrap();
    assert_eq!(
        aac.track().codec,
        Mpeg4Codec::Aac {
            audio_specific_config: ASC.to_vec()
        }
    );
    assert_eq!((aac.track().sample_rate, aac.track().channels), (22_050, 1));
    // Codec audio connu mais non décodé : la piste est retenue, comme par Symphonia.
    let other = open(build_file(
        &test_track(audio_entry(b"ac-3", 2, 48_000, &[]), 3),
        &TestLayout::default(),
    ))
    .unwrap();
    assert_eq!(other.track().codec, Mpeg4Codec::Other(*b"ac-3"));
    // Aucune piste audio.
    let video = test_track(atom(b"avc1", &[0; 78]), 3);
    assert!(open(build_file(&video, &TestLayout::default())).is_err());
}

#[test]
fn seeks_to_any_packet() {
    let track = test_track(alac_entry(&COOKIE, 2, 44_100), 60);
    let all = expected(&track);
    for layout in layouts() {
        let mut reader = open(build_file(&track, &layout)).unwrap();
        for index in (0..=60).rev().chain([3, 59, 0, 17]) {
            reader.seek_to_packet(index);
            assert_eq!(reader.position(), index);
            let packet = reader.next_packet().unwrap().map(|packet| {
                (
                    packet.index,
                    packet.time,
                    packet.duration,
                    packet.data.to_vec(),
                )
            });
            assert_eq!(
                packet.as_ref(),
                all.get(index as usize),
                "{layout:?} {index}"
            );
        }
        for (index, entry) in all.iter().enumerate() {
            assert_eq!(reader.packet_time(index as u32), entry.1);
            assert_eq!(reader.packet_at_time(entry.1), index as u32);
            assert_eq!(
                reader.packet_at_time(entry.1 + u64::from(entry.2) - 1),
                index as u32
            );
        }
        let end = all
            .last()
            .map(|entry| entry.1 + u64::from(entry.2))
            .unwrap();
        assert_eq!(reader.packet_at_time(end), 60);
        assert_eq!(reader.track().table.duration(), end);
    }
}

#[test]
fn reads_edit_list_and_itunes_gapless_data() {
    let mut track = test_track(aac_entry(&ASC, 2, 44_100), 10);
    track.edit = Some((9000, 2112));
    let smpb = " 00000000 00000840 000001C4 0000000000002328 00000000 00000000".to_string();
    let layout = TestLayout {
        smpb: Some(smpb),
        movie_timescale: 44_100,
        ..TestLayout::default()
    };
    let reader = open(build_file(&track, &layout)).unwrap();
    assert_eq!(
        reader.track().edit,
        Some(Mpeg4Edit {
            media_time: 2112,
            duration: 9000,
            movie_timescale: 44_100
        })
    );
    assert_eq!(
        reader.track().smpb,
        Some(Mpeg4Smpb {
            delay: 2112,
            padding: 452,
            length: 9000
        })
    );
    assert_eq!(parse_smpb(b" 00000000 00000840"), None);
    assert_eq!(parse_smpb(b"zz 0 0 0"), None);
}

/// Aucun préfixe ni aucune altération d'un fichier ne doit provoquer de panique.
#[test]
fn survives_truncated_and_corrupted_files() {
    let track = test_track(alac_entry(&COOKIE, 2, 44_100), 30);
    for layout in [
        TestLayout::default(),
        TestLayout {
            moov_last: true,
            large_boxes: true,
            ..TestLayout::default()
        },
        TestLayout {
            fragment_packets: 3,
            ..TestLayout::default()
        },
    ] {
        let file = build_file(&track, &layout);
        for len in 0..file.len() {
            if let Ok(mut reader) = open(file[..len].to_vec()) {
                read_all(&mut reader);
            }
        }
        let mut random = crate::decoder::alac::alac_test_encoder::TestRandom(0xDEAD_BEEF);
        for _ in 0..3000 {
            let mut damaged = file.clone();
            for _ in 0..1 + random.next() % 4 {
                let at = random.next() as usize % damaged.len();
                damaged[at] = random.next() as u8;
            }
            if let Ok(mut reader) = open(damaged) {
                let count = reader.packet_count();
                read_all(&mut reader);
                for index in [0, count / 2, count] {
                    reader.seek_to_packet(index);
                    let _ = reader.next_packet();
                    let _ = reader.packet_at_time(random.next() % 100_000);
                }
            }
        }
    }
}

#[test]
fn reads_public_corpus_fixtures_without_panic() {
    let Some(directory) = corpus_dir() else {
        eprintln!("Corpus public absent : test sauté");
        return;
    };
    let files = mpeg4_files(&directory);
    assert!(!files.is_empty());
    for path in files {
        let bytes = std::fs::read(&path).unwrap();
        if let Ok(mut reader) = open(bytes) {
            let packets = read_all(&mut reader);
            if path.ends_with("mutagen/tests/data/alac.m4a") {
                assert!(matches!(reader.track().codec, Mpeg4Codec::Alac { .. }));
                assert_eq!(packets.len(), 40);
            }
        }
    }
}

/// Paquets (horodatage, durée, données) et configuration du codec, comparés à ceux du
/// démultiplexeur isomp4 de Symphonia sur des fichiers réels : AAC et ALAC.
/// Dossiers : `MP4_COMPARE_DIRS` (séparés par `;`), par défaut le corpus public.
#[cfg(feature = "compare-symphonia")]
#[test]
#[ignore = "lit des fichiers réels : MP4_COMPARE_DIRS=<dossier;dossier>"]
fn packets_match_symphonia_isomp4() {
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let directories: Vec<PathBuf> = match std::env::var("MP4_COMPARE_DIRS") {
        Ok(list) => list
            .split(';')
            .filter(|item| !item.is_empty())
            .map(PathBuf::from)
            .collect(),
        Err(_) => corpus_dir().into_iter().collect(),
    };
    let (mut compared, mut skipped, mut packets_total) = (0, Vec::new(), 0u64);
    let mut mismatches = Vec::new();
    for path in directories
        .iter()
        .flat_map(|directory| mpeg4_files(directory))
    {
        let bytes = std::fs::read(&path).unwrap();
        let source =
            MediaSourceStream::new(Box::new(Cursor::new(bytes.clone())), Default::default());
        let probed = symphonia::default::get_probe().probe(
            &Hint::new(),
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        );
        let mut theirs = match probed {
            Ok(format) => format,
            Err(error) => {
                skipped.push(format!("{} : Symphonia {error}", path.display()));
                continue;
            }
        };
        let Some(track) = theirs.default_track(TrackType::Audio) else {
            skipped.push(format!("{} : aucune piste Symphonia", path.display()));
            continue;
        };
        let track_id = track.id;
        let extra = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .and_then(|audio| audio.extra_data.clone());
        let mut ours = match open(bytes) {
            Ok(reader) => reader,
            Err(error) => {
                mismatches.push(format!("{} : ouverture maison {error}", path.display()));
                continue;
            }
        };
        let config = match &ours.track().codec {
            Mpeg4Codec::Alac { cookie } => Some(cookie.clone()),
            Mpeg4Codec::Aac {
                audio_specific_config,
            } => Some(audio_specific_config.clone()),
            // FLAC : Symphonia ne range pas le STREAMINFO de la même façon ; non comparé.
            Mpeg4Codec::Flac { .. }
            | Mpeg4Codec::Ac3 { .. }
            | Mpeg4Codec::Opus { .. }
            | Mpeg4Codec::MpegAudio { .. }
            | Mpeg4Codec::Amr { .. }
            | Mpeg4Codec::Other(_) => None,
        };
        if ours.track().id != track_id
            || (config.is_some() && config.as_deref() != extra.as_deref())
        {
            mismatches.push(format!(
                "{} : piste {} / {track_id} ou configuration différente",
                path.display(),
                ours.track().id
            ));
            continue;
        }
        let mut index = 0u64;
        loop {
            let packet = match theirs.next_packet() {
                Ok(Some(packet)) => Some(packet),
                Ok(None) => None,
                Err(SymphoniaError::IoError(error))
                    if error.kind() == io::ErrorKind::UnexpectedEof =>
                {
                    None
                }
                Err(error) => {
                    skipped.push(format!(
                        "{} : lecture Symphonia {error} au paquet {index}",
                        path.display()
                    ));
                    break;
                }
            };
            let packet = match packet {
                Some(packet) if packet.track_id != track_id => continue,
                other => other,
            };
            let mine = ours.next_packet().unwrap();
            match (packet, mine) {
                (None, None) => break,
                (Some(theirs), Some(mine))
                    if theirs.pts.get() == mine.time as i64
                        && theirs.dur.get() == u64::from(mine.duration)
                        && &*theirs.data == mine.data => {}
                (theirs, mine) => {
                    mismatches.push(format!(
                        "{} : paquet {index} différent (Symphonia {:?}, maison {:?})",
                        path.display(),
                        theirs.map(|packet| (
                            packet.pts.get(),
                            packet.dur.get(),
                            packet.data.len()
                        )),
                        mine.map(|packet| (packet.time, packet.duration, packet.data.len())),
                    ));
                    break;
                }
            }
            index += 1;
        }
        packets_total += index;
        compared += 1;
    }
    eprintln!("{compared} fichiers comparés, {packets_total} paquets ; ignorés : {skipped:#?}");
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}
