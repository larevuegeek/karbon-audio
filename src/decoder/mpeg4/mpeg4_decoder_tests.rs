use super::mpeg4_decoder::gapless_window;
use super::mpeg4_packet_decoder::make_packet_decoder;
use super::*;
use crate::decoder::alac::alac_test_encoder::{
    TestPacket, TestStream, encode_packet, test_signal,
};
use crate::decoder::{AudioDecoder, DecoderOptions};
use crate::decoder::opus::{OpusDecoder, OpusHeader, opus_packet_duration};
use crate::source::format::mpeg4::mpeg4_test_file::{
    TestLayout, TestTrack, aac_entry, alac_entry, atom, audio_entry, build_file,
};
use crate::source::format::mpeg4::{Mpeg4Codec, Mpeg4Edit, Mpeg4Reader, Mpeg4Smpb};
use std::io::{self, Cursor};

const FRAME: usize = 4096;

/// Fichier ALAC : `frames` échantillons par canal (dernier paquet partiel), plans attendus.
fn alac_file(
    channels: u8,
    frames: usize,
    timescale: u32,
    edit: Option<(u64, i64)>,
    layout: &TestLayout,
) -> (Vec<u8>, Vec<Vec<i32>>) {
    let stream = TestStream::new(16, channels, FRAME as u32);
    let planes: Vec<Vec<i32>> = (0..channels)
        .map(|channel| test_signal(frames, 16, 40 + u64::from(channel)))
        .collect();
    let mut packets = Vec::new();
    let mut durations = Vec::new();
    for start in (0..frames).step_by(FRAME) {
        let end = (start + FRAME).min(frames);
        let slices: Vec<&[i32]> = planes.iter().map(|plane| &plane[start..end]).collect();
        packets.push(encode_packet(&stream, &TestPacket::default(), &slices));
        durations.push(((end - start) as u64 * u64::from(timescale) / 44_100) as u32);
    }
    let track = TestTrack {
        entry: alac_entry(&stream.cookie(), u16::from(channels), 44_100),
        timescale,
        packets,
        durations,
        edit,
    };
    // ALAC stéréo : ordre identique en sortie.
    (build_file(&track, layout), planes)
}

fn open(bytes: &[u8], gapless: bool) -> io::Result<Mpeg4Decoder> {
    Mpeg4Decoder::from_source(
        Box::new(Cursor::new(bytes.to_vec())),
        DecoderOptions { gapless },
    )
}

fn decode_all(decoder: &mut Mpeg4Decoder) -> Vec<Vec<i32>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    planes
}

fn slice(planes: &[Vec<i32>], from: usize, to: usize) -> Vec<Vec<i32>> {
    planes
        .iter()
        .map(|plane| plane[from.min(plane.len())..to.min(plane.len())].to_vec())
        .collect()
}

#[test]
fn decodes_alac_files_bit_exactly() {
    for layout in [
        TestLayout::default(),
        TestLayout {
            moov_last: true,
            large_boxes: true,
            co64: true,
            ..TestLayout::default()
        },
        TestLayout {
            fragment_packets: 2,
            ..TestLayout::default()
        },
    ] {
        for frames in [0, 1, 4095, 4096, 4097, 3 * FRAME + 1234] {
            let (file, planes) = alac_file(2, frames, 44_100, None, &layout);
            for gapless in [true, false] {
                let mut decoder = open(&file, gapless).unwrap();
                assert_eq!(decoder.total_frames(), Some(frames as u64));
                assert_eq!(decode_all(&mut decoder), planes, "{layout:?} {frames}");
            }
        }
    }
}

#[test]
fn trims_encoder_delay_and_padding_in_gapless_mode() {
    let frames = 5 * FRAME + 100;
    // Liste d'éditions : 1000 échantillons de délai, 500 de remplissage.
    let edit = Some(((frames - 1500) as u64, 1000));
    let layout = TestLayout {
        movie_timescale: 44_100,
        ..TestLayout::default()
    };
    let (file, planes) = alac_file(2, frames, 44_100, edit, &layout);
    let mut decoder = open(&file, true).unwrap();
    assert_eq!(decoder.total_frames(), Some((frames - 1500) as u64));
    assert_eq!(decode_all(&mut decoder), slice(&planes, 1000, frames - 500));
    let mut raw = open(&file, false).unwrap();
    assert_eq!(raw.total_frames(), Some(frames as u64));
    assert_eq!(decode_all(&mut raw), planes);

    // iTunSMPB seul : délai 2112, durée utile 15000.
    let smpb = " 00000000 00000840 00000000 0000000000003A98".to_string();
    let layout = TestLayout {
        smpb: Some(smpb),
        ..TestLayout::default()
    };
    let (file, planes) = alac_file(1, frames, 44_100, None, &layout);
    let mut decoder = open(&file, true).unwrap();
    assert_eq!(decoder.total_frames(), Some(15_000));
    assert_eq!(
        decode_all(&mut decoder),
        slice(&planes, 2112, 2112 + 15_000)
    );
}

/// Décoder après un déplacement donne exactement le décodage linéaire à la même position.
#[test]
fn seeks_to_the_exact_sample() {
    let frames = 6 * FRAME + 777;
    let cases = [
        (44_100, None, TestLayout::default()),
        // Échelle de temps double de la fréquence : conversions de positions.
        (88_200, None, TestLayout::default()),
        (
            44_100,
            Some(((frames - 3000) as u64, 1234)),
            TestLayout {
                movie_timescale: 44_100,
                ..TestLayout::default()
            },
        ),
        (
            44_100,
            None,
            TestLayout {
                fragment_packets: 3,
                ..TestLayout::default()
            },
        ),
    ];
    for (timescale, edit, layout) in cases {
        let (file, _) = alac_file(2, frames, timescale, edit, &layout);
        for gapless in [true, false] {
            let mut decoder = open(&file, gapless).unwrap();
            let linear = decode_all(&mut decoder);
            let total = decoder.total_frames().unwrap();
            assert_eq!(total as usize, linear[0].len());
            for target in [
                0,
                1,
                4095,
                4096,
                4097,
                10_000,
                total / 2,
                total - 1,
                total,
                total + 50,
                3,
            ] {
                let reached = decoder.seek(target).unwrap();
                assert_eq!(reached, target.min(total));
                let after = decode_all(&mut decoder);
                assert_eq!(
                    after,
                    slice(&linear, reached as usize, linear[0].len()),
                    "{timescale} {edit:?} {gapless} {target}"
                );
            }
        }
    }
}

#[test]
fn decodes_multichannel_files_in_wave_order() {
    let (file, alac_order) = alac_file(6, 2 * FRAME + 5, 44_100, None, &TestLayout::default());
    let decoded = decode_all(&mut open(&file, true).unwrap());
    // C L R Ls Rs LFE → L R C LFE Ls Rs.
    for (output, source) in [0, 1, 2, 3, 4, 5].into_iter().zip([1, 2, 0, 5, 3, 4]) {
        assert_eq!(decoded[output], alac_order[source]);
    }
}

#[test]
fn skips_corrupted_packets() {
    let (mut file, planes) = alac_file(2, 4 * FRAME, 44_100, None, &TestLayout::default());
    // Second paquet : en-tête d'élément invalide (bits inutilisés non nuls).
    let first = find(&file, &packet_prefix(&planes, 1));
    file[first + 1] |= 0x01;
    let mut decoder = open(&file, true).unwrap();
    let decoded = decode_all(&mut decoder);
    assert_eq!(decoder.decode_errors(), 1);
    let expected: Vec<Vec<i32>> = planes
        .iter()
        .map(|plane| [&plane[..FRAME], &plane[2 * FRAME..]].concat())
        .collect();
    assert_eq!(decoded, expected);
}

fn packet_prefix(planes: &[Vec<i32>], index: usize) -> Vec<u8> {
    let stream = TestStream::new(16, 2, FRAME as u32);
    let slices: Vec<&[i32]> = planes
        .iter()
        .map(|plane| &plane[index * FRAME..(index + 1) * FRAME])
        .collect();
    encode_packet(&stream, &TestPacket::default(), &slices)[..64].to_vec()
}

fn find(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap()
}

#[test]
fn opens_the_aac_path_with_its_configuration_and_gapless_window() {
    let track = TestTrack {
        entry: aac_entry(&[0x12, 0x10], 2, 44_100),
        timescale: 44_100,
        packets: vec![vec![0x21, 0x00]; 12],
        durations: vec![1024; 12],
        edit: Some((12 * 1024 - 2112 - 300, 2112)),
    };
    let layout = TestLayout {
        movie_timescale: 44_100,
        ..TestLayout::default()
    };
    let file = build_file(&track, &layout);
    let reader = Mpeg4Reader::open(Box::new(Cursor::new(file.clone()))).unwrap();
    let track = reader.track();
    assert_eq!(
        track.codec,
        Mpeg4Codec::Aac {
            audio_specific_config: vec![0x12, 0x10]
        }
    );
    assert_eq!(
        gapless_window(track, 44_100, 12 * 1024),
        Some((2112, 12 * 1024 - 300))
    );
    assert_eq!(super::mpeg4_packet_decoder::preroll_packets(track), 2);
    // Décodeur AAC branché : ASC 0x12 0x10 = AAC-LC 44,1 kHz stéréo, sortie flottante.
    let decoder = make_packet_decoder(track).unwrap();
    assert_eq!(decoder.spec().sample_rate, 44_100);
    assert_eq!(decoder.spec().channels, 2);
    assert_eq!(decoder.spec().format, crate::decoder::SampleFormat::Float);
    assert!(open(&file, true).is_ok());
}

#[test]
fn chooses_the_gapless_window() {
    let reader = Mpeg4Reader::open(Box::new(Cursor::new(
        alac_file(1, 10, 44_100, None, &TestLayout::default()).0,
    )))
    .unwrap();
    let mut track = reader.track().clone();
    let total = 100_000;
    assert_eq!(gapless_window(&track, 44_100, total), None);
    // iTunSMPB : délai et durée utile, ou remplissage si la durée manque.
    track.smpb = Some(Mpeg4Smpb {
        delay: 2112,
        padding: 1000,
        length: 90_000,
    });
    assert_eq!(gapless_window(&track, 44_100, total), Some((2112, 92_112)));
    track.smpb = Some(Mpeg4Smpb {
        delay: 2112,
        padding: 1000,
        length: 0,
    });
    assert_eq!(gapless_window(&track, 44_100, total), Some((2112, 99_000)));
    track.smpb = Some(Mpeg4Smpb {
        delay: 0,
        padding: 0,
        length: 0,
    });
    assert_eq!(gapless_window(&track, 44_100, total), None);
    // Édition : prioritaire ; la durée exacte d'iTunSMPB est reprise si le délai concorde.
    track.edit = Some(Mpeg4Edit {
        media_time: 2112,
        duration: 2000,
        movie_timescale: 1000,
    });
    assert_eq!(
        gapless_window(&track, 44_100, total),
        Some((2112, 2112 + 88_200))
    );
    track.smpb = Some(Mpeg4Smpb {
        delay: 2112,
        padding: 0,
        length: 88_190,
    });
    assert_eq!(
        gapless_window(&track, 44_100, total),
        Some((2112, 2112 + 88_190))
    );
    // Édition neutre : iTunSMPB décide.
    track.edit = Some(Mpeg4Edit {
        media_time: 0,
        duration: total,
        movie_timescale: 44_100,
    });
    assert_eq!(
        gapless_window(&track, 44_100, total),
        Some((2112, 2112 + 88_190))
    );
    track.smpb = None;
    assert_eq!(gapless_window(&track, 44_100, total), None);
}

#[test]
fn seeks_in_public_corpus_alac_file() {
    let Some(directory) = crate::source::format::mpeg4::mpeg4_test_file::corpus_dir() else {
        eprintln!("Corpus public absent : test sauté");
        return;
    };
    let path = directory.join("mutagen/tests/data/alac.m4a");
    let bytes = std::fs::read(path).unwrap();
    let mut decoder = open(&bytes, true).unwrap();
    let linear = decode_all(&mut decoder);
    let total = linear[0].len() as u64;
    assert_eq!(decoder.total_frames(), Some(total));
    for target in [0, 1, 4096, 100_000, total - 1, total] {
        decoder.seek(target).unwrap();
        assert_eq!(
            decode_all(&mut decoder),
            slice(&linear, target as usize, total as usize)
        );
    }
}

/// Fichiers ALAC réels (`MP4_COMPARE_DIRS`, séparés par `;`) : décoder après un déplacement
/// donne exactement le décodage linéaire, en mode sans blanc et brut.
#[test]
#[ignore = "lit des fichiers réels : MP4_COMPARE_DIRS=<dossier;dossier>"]
fn seeks_exactly_in_local_alac_files() {
    use crate::source::format::mpeg4::mpeg4_test_file::mpeg4_files;
    let list = std::env::var("MP4_COMPARE_DIRS").unwrap_or_default();
    let mut checked = 0;
    for path in list
        .split(';')
        .filter(|item| !item.is_empty())
        .flat_map(|directory| mpeg4_files(std::path::Path::new(directory)))
    {
        let bytes = std::fs::read(&path).unwrap();
        let is_alac = Mpeg4Reader::open(Box::new(Cursor::new(bytes.clone())))
            .is_ok_and(|reader| matches!(reader.track().codec, Mpeg4Codec::Alac { .. }));
        if !is_alac {
            continue;
        }
        for gapless in [true, false] {
            let mut decoder = open(&bytes, gapless).unwrap();
            let linear = decode_all(&mut decoder);
            let total = linear[0].len() as u64;
            assert_eq!(decoder.total_frames(), Some(total), "{}", path.display());
            for target in [
                total / 3,
                1,
                total.saturating_sub(4097),
                4096 * 7 + 13,
                total.saturating_sub(1),
                0,
            ] {
                decoder.seek(target).unwrap();
                // Comparaison sur deux secondes après la cible.
                let mut planes = vec![Vec::new(); linear.len()];
                while planes[0].len() < 88_200 {
                    let Some(block) = decoder.next_block().unwrap() else {
                        break;
                    };
                    for (channel, plane) in planes.iter_mut().enumerate() {
                        plane.extend_from_slice(block.int_plane(channel).unwrap());
                    }
                }
                let end = (target as usize + planes[0].len()).min(linear[0].len());
                assert_eq!(
                    slice(&planes, 0, end - target as usize),
                    slice(&linear, target as usize, end),
                    "{} {target}",
                    path.display()
                );
            }
        }
        checked += 1;
    }
    eprintln!("{checked} fichiers ALAC vérifiés");
}


/// Paquets audio et en-tête d'un fichier Ogg Opus (premier flux, sans contrôle des CRC).
fn ogg_opus_packets(data: &[u8]) -> (OpusHeader, Vec<Vec<u8>>) {
    let (mut packets, mut current, mut position) = (Vec::new(), Vec::new(), 0);
    while position + 27 <= data.len() && &data[position..position + 4] == b"OggS" {
        let segments = usize::from(data[position + 26]);
        let mut body = position + 27 + segments;
        for &size in &data[position + 27..position + 27 + segments] {
            current.extend_from_slice(&data[body..body + usize::from(size)]);
            body += usize::from(size);
            if size < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        position = body;
    }
    let audio = packets.split_off(2);
    (OpusHeader::parse_ogg(&packets[0]).unwrap(), audio)
}

/// Échantillons flottants entrelacés de tout le fichier.
fn decode_float(decoder: &mut Mpeg4Decoder) -> Vec<f32> {
    let channels = usize::from(decoder.spec().channels);
    let mut samples = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        for frame in 0..block.frames {
            for channel in 0..channels {
                samples.push(block.float_plane(channel).unwrap()[frame]);
            }
        }
    }
    samples
}

/// Paquets Opus vides ou mal formés dans une piste MPEG-4 : masqués sur leur durée de table,
/// reconstruits avec la redondance (FEC) du paquet suivant ; durée totale intacte.
#[test]
fn conceals_unreadable_opus_packets_with_fec() {
    let (header, packets) = ogg_opus_packets(include_bytes!("../ogg/ogg_fixture_opus_fec_stereo.opus"));
    let channels = header.channels;
    let mut dops = vec![0, channels as u8];
    dops.extend(header.pre_skip.to_be_bytes());
    dops.extend(48_000u32.to_be_bytes());
    dops.extend([0, 0, 0]);
    let unreadable: Vec<bool> = (0..packets.len()).map(|index| index > 3 && index % 9 < 2 && index + 1 < packets.len()).collect();
    let damaged: Vec<Vec<u8>> = packets
        .iter()
        .zip(&unreadable)
        .enumerate()
        .map(|(index, (packet, &lost))| match (lost, index % 2) {
            (false, _) => packet.clone(),
            (true, 0) => Vec::new(),
            // Code 1 de longueur impaire : structure invalide.
            (true, _) => vec![packet[0] | 1, 1, 2, 3],
        })
        .collect();
    let track = TestTrack {
        entry: audio_entry(b"Opus", channels as u16, 48_000, &atom(b"dOps", &dops)),
        timescale: 48_000,
        packets: damaged.clone(),
        durations: vec![960; packets.len()],
        edit: None,
    };
    let mut decoder = open(&build_file(&track, &TestLayout::default()), true).unwrap();
    let decoded = decode_float(&mut decoder);
    assert_eq!(decoder.concealed_packets(), unreadable.iter().filter(|&&lost| lost).count() as u64);

    let (expected, recovered) = opus_packets_reference(&header, &damaged, &vec![960; packets.len()], &unreadable, true);
    assert!(recovered > 5);
    assert_eq!(decoded.len(), (packets.len() * 960 - usize::from(header.pre_skip)) * channels);
    assert!(decoded == expected[usize::from(header.pre_skip) * channels..]);
}

/// Décodage paquet par paquet : chaque paquet `unreadable` est masqué sur sa durée de table
/// (`durations`), reconstruit avec la redondance du suivant si `fec`. Rend la sortie
/// entrelacée et les trames reconstruites.
fn opus_packets_reference(
    header: &OpusHeader,
    packets: &[Vec<u8>],
    durations: &[usize],
    unreadable: &[bool],
    fec: bool,
) -> (Vec<f32>, u64) {
    let mut decoder = OpusDecoder::new(header);
    let mut output = Vec::new();
    for (index, packet) in packets.iter().enumerate() {
        let duration = durations[index];
        let frames = match packets.get(index + 1) {
            Some(next) if unreadable[index] && fec => decoder.conceal_with_fec(duration, next),
            _ if unreadable[index] => decoder.conceal(duration),
            _ => decoder.decode(packet),
        };
        let block = decoder.block(frames);
        for frame in 0..frames {
            for channel in 0..header.channels {
                output.push(block.float_plane(channel).unwrap()[frame]);
            }
        }
    }
    (output, decoder.recovered_frames())
}

/// Fichiers MPEG-4 Opus réels (`OPUS_FEC_DIR`, .mp4) dont un paquet sur dix environ est
/// rendu illisible sur place (code 3 sans trame) : sortie identique au décodage paquet par
/// paquet avec FEC, et RSB des paquets perdus face au masquage pur.
#[test]
#[ignore = "fichiers externes : variable OPUS_FEC_DIR"]
fn opus_fec_on_real_mp4_files() {
    let directory = std::env::var("OPUS_FEC_DIR").expect("OPUS_FEC_DIR");
    let mut paths: Vec<_> = std::fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    for path in paths.into_iter().filter(|path| path.extension().is_some_and(|extension| extension == "mp4")) {
        let bytes = std::fs::read(&path).unwrap();
        let mut reader = Mpeg4Reader::open(Box::new(Cursor::new(bytes.clone()))).unwrap();
        let Mpeg4Codec::Opus { dops } = reader.track().codec.clone() else { continue };
        let header = OpusHeader::parse_dops(&dops).unwrap();
        let mut packets = Vec::new();
        while let Some(packet) = reader.next_packet().unwrap() {
            packets.push(packet.data.to_vec());
        }
        let mut seed = 0x1234_5678u32;
        let unreadable: Vec<bool> = (0..packets.len())
            .map(|index| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                index > 3 && index + 2 < packets.len() && seed % 10 == 0
            })
            .collect();
        let mut damaged_file = bytes.clone();
        let mut damaged = packets.clone();
        let mut search = 0;
        for (index, packet) in packets.iter().enumerate() {
            let offset = search + find(&bytes[search..], packet);
            search = offset + packet.len();
            if unreadable[index] && packet.len() >= 2 {
                damaged_file[offset] = packet[0] | 3;
                damaged_file[offset + 1] = 0;
                damaged[index][0] = packet[0] | 3;
                damaged[index][1] = 0;
            }
        }
        let decoded = decode_float(&mut open(&damaged_file, true).unwrap());
        let lossless = decode_float(&mut open(&bytes, true).unwrap());
        let durations: Vec<usize> = packets.iter().map(|packet| opus_packet_duration(packet)).collect();
        let (fec, recovered) = opus_packets_reference(&header, &damaged, &durations, &unreadable, true);
        let (plc, _) = opus_packets_reference(&header, &damaged, &durations, &unreadable, false);
        let skip = usize::from(header.pre_skip) * header.channels;
        assert!(decoded.len() == lossless.len() && decoded == fec[skip..skip + decoded.len()], "{}", path.display());
        let snr = |output: &[f32]| {
            let (mut signal, mut error, mut position) = (0f64, 0f64, 0usize);
            for (index, packet) in packets.iter().enumerate() {
                let samples = opus_packet_duration(packet) * header.channels;
                if unreadable[index] && position >= skip {
                    let span = position - skip..(position - skip + samples).min(lossless.len());
                    for (&reference, &value) in lossless[span.clone()].iter().zip(&output[skip..][span]) {
                        signal += f64::from(reference) * f64::from(reference);
                        error += f64::from(value - reference) * f64::from(value - reference);
                    }
                }
                position += samples;
            }
            10.0 * (signal / error.max(1e-20)).log10()
        };
        eprintln!(
            "{} : {} paquets illisibles sur {}, {recovered} trames FEC, RSB global des paquets perdus : FEC {:.1} dB, PLC {:.1} dB",
            path.file_name().unwrap().to_string_lossy(),
            unreadable.iter().filter(|&&lost| lost).count(),
            packets.len(),
            snr(&fec),
            snr(&plc),
        );
    }
}
