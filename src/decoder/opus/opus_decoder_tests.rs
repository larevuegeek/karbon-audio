use super::*;
use crate::decoder::{DecoderOptions, PacketDecoder, open_audio_decoder};
use std::io::Write;

/// Décode `OPUS_DUMP_IN` (fichier Ogg Opus) en flottants entrelacés dans `OPUS_DUMP_OUT`.
#[test]
#[ignore = "outil de mise au point : variables OPUS_DUMP_IN et OPUS_DUMP_OUT"]
fn dump_decoded_samples() {
    let (Ok(input), Ok(output)) = (std::env::var("OPUS_DUMP_IN"), std::env::var("OPUS_DUMP_OUT")) else {
        return;
    };
    let mut decoder = open_audio_decoder(&input, DecoderOptions::default()).unwrap();
    let channels = usize::from(decoder.spec().channels);
    let mut file = std::io::BufWriter::new(std::fs::File::create(output).unwrap());
    while let Some(block) = decoder.next_block().unwrap() {
        for frame in 0..block.frames {
            for channel in 0..channels {
                file.write_all(&block.float_plane(channel).unwrap()[frame].to_le_bytes()).unwrap();
            }
        }
    }
}

fn header(channels: usize, streams: usize, coupled: usize, mapping: &[u8], gain: i16) -> OpusHeader {
    OpusHeader {
        channels,
        pre_skip: 0,
        input_rate: 48_000,
        output_gain: gain,
        family: if channels > 2 || streams > 1 { 1 } else { 0 },
        streams,
        coupled,
        mapping: mapping.to_vec(),
    }
}

/// Paquet CELT 20 ms, mono ou stéréo, au contenu pseudo-aléatoire (forme auto-délimitée
/// si demandé).
fn celt_packet(stereo: bool, len: usize, seed: u32, self_delimited: bool) -> Vec<u8> {
    let mut packet = vec![0xF8 | if stereo { 4 } else { 0 }];
    if self_delimited {
        packet.push(len as u8);
    }
    packet.extend((0..len).map(|i| (seed.wrapping_mul(2_654_435_761).rotate_left(i as u32) >> 5) as u8));
    packet
}

#[test]
fn multistream_routes_streams_and_mutes_unmapped_channels() {
    // 3 canaux Vorbis (G, C, D) : flux couplé en G et D, centre muet, rendu en WAVE (G, D, C).
    let mut decoder = OpusDecoder::new(&header(3, 1, 1, &[0, 255, 1], 0));
    let frames = decoder.decode(&celt_packet(true, 60, 3, false));
    assert_eq!(frames, 960);
    let block = decoder.block(frames);
    assert!(block.float_plane(2).unwrap().iter().all(|&value| value == 0.0));
    assert!(block.float_plane(0).unwrap().iter().any(|&value| value != 0.0));
    // Deux flux : un couplé puis un mono, le premier en forme auto-délimitée.
    let mut decoder = OpusDecoder::new(&header(3, 2, 1, &[0, 1, 2], 0));
    let mut packet = celt_packet(true, 50, 5, true);
    packet.extend(celt_packet(false, 40, 7, false));
    assert_eq!(decoder.decode(&packet), 960);
    // Durées différentes entre flux : paquet masqué, de la durée annoncée.
    let mut packet = celt_packet(true, 50, 5, true);
    packet.extend([0xF0, 1, 2, 3]);
    assert_eq!(decoder.decode(&packet), 960);
}

#[test]
fn output_gain_scales_the_samples() {
    let packet = celt_packet(false, 80, 11, false);
    let mut plain = OpusDecoder::new(&header(1, 1, 0, &[0], 0));
    let mut louder = OpusDecoder::new(&header(1, 1, 0, &[0], 6 * 256));
    let frames = plain.decode(&packet);
    assert_eq!(louder.decode(&packet), frames);
    let ratio = 10f32.powf(6.0 / 20.0);
    for (a, b) in plain.block(frames).float_plane(0).unwrap().iter().zip(louder.block(frames).float_plane(0).unwrap()) {
        assert!((a * ratio - b).abs() <= 1e-4 * a.abs().max(1e-3));
    }
}

#[test]
fn unreadable_packets_are_concealed_with_their_duration() {
    let mut decoder = OpusDecoder::new(&header(2, 1, 1, &[0, 1], 0));
    assert_eq!(decoder.decode(&celt_packet(true, 60, 1, false)), 960);
    // Code 1 de longueur impaire : invalide, masqué sur 2 × 20 ms.
    assert_eq!(decoder.decode(&[0xFD, 1, 2, 3]), 1920);
    assert_eq!(decoder.decode(&[]), 0);
    let block = decoder.block(1920);
    assert!(block.float_plane(0).unwrap().iter().all(|value| value.is_finite()));
}

/// SILK large bande mono, 20 ms, encodé avec FEC (trames LBRR) par libopus.
const FEC_MONO: &[u8] = include_bytes!("../ogg/ogg_fixture_opus_fec_mono.opus");

/// Sortie entrelacée du dernier bloc.
fn interleaved(decoder: &OpusDecoder, frames: usize, channels: usize) -> Vec<f32> {
    let block = decoder.block(frames);
    (0..frames).flat_map(|frame| (0..channels).map(move |channel| (frame, channel)))
        .map(|(frame, channel)| block.float_plane(channel).unwrap()[frame])
        .collect()
}

/// Forme auto-délimitée d'un paquet code 0 (longueur ajoutée après le TOC).
fn self_delimited(packet: &[u8]) -> Vec<u8> {
    let len = packet.len() - 1;
    let mut out = vec![packet[0]];
    if len < 252 {
        out.push(len as u8);
    } else {
        out.extend([(252 + len % 4) as u8, ((len - 252) / 4) as u8]);
    }
    out.extend_from_slice(&packet[1..]);
    out
}

#[test]
fn fec_rebuilds_the_lost_packet_from_the_next_one() {
    let packets = ogg_packets(FEC_MONO);
    let header = OpusHeader::parse_ogg(&packets[0]).unwrap();
    let audio = &packets[2..];
    // Pertes isolées : FEC si le paquet suivant porte de la redondance, sinon masquage pur,
    // identique au chemin `conceal`.
    let (mut fec, mut plc) = (OpusDecoder::new(&header), OpusDecoder::new(&header));
    let mut recovered = 0;
    for (index, packet) in audio.iter().enumerate() {
        if index % 7 == 3 {
            let frames = fec.decode_with_fec(&audio[index + 1]);
            assert_eq!(frames, 960);
            assert_eq!(plc.conceal(960), 960);
            let same = interleaved(&fec, 960, 1) == interleaved(&plc, 960, 1);
            if fec.recovered_frames() == 1 {
                recovered += 1;
                assert!(!same && interleaved(&fec, 960, 1).iter().all(|value| value.is_finite()));
            } else {
                assert!(same, "paquet {index} sans redondance : masquage pur attendu");
            }
            // Le décodeur FEC a divergé : on le recale pour la suite.
            fec = OpusDecoder::new(&header);
            plc = OpusDecoder::new(&header);
            continue;
        }
        assert_eq!(fec.decode(packet), plc.decode(packet));
    }
    assert!(recovered > 5, "{recovered} trames reconstruites");
}

#[test]
fn fec_durations_and_fallbacks() {
    let packets = ogg_packets(FEC_MONO);
    let header = OpusHeader::parse_ogg(&packets[0]).unwrap();
    let audio = &packets[2..];
    let mut decoder = OpusDecoder::new(&header);
    for packet in &audio[..5] {
        decoder.decode(packet);
    }
    // 40 ms perdus : 20 ms masqués puis 20 ms reconstruits ; durée arrondie à 2,5 ms.
    assert_eq!(decoder.conceal_with_fec(1920, &audio[6]), 1920);
    assert_eq!(decoder.recovered_frames(), 1);
    assert_eq!(decoder.conceal_with_fec(1000, &audio[7]), 1080);
    // Durée plus courte que la trame suivante, paquet suivant illisible, vide ou CELT : masquage.
    let recovered = decoder.recovered_frames();
    assert_eq!(decoder.conceal_with_fec(480, &audio[8]), 480);
    assert_eq!(decoder.conceal_with_fec(960, &[0xFD, 1, 2, 3]), 960);
    assert_eq!(decoder.conceal_with_fec(960, &[]), 960);
    assert_eq!(decoder.conceal_with_fec(960, &celt_packet(false, 60, 2, false)), 960);
    assert_eq!(decoder.recovered_frames(), recovered);
    assert!(interleaved(&decoder, 960, 1).iter().all(|value| value.is_finite()));
    // Conteneur : durée 0 → durée du dernier paquet ; validité de structure.
    assert_eq!(PacketDecoder::conceal(&mut decoder, 0, Some(&audio[9])).unwrap().frames, 960);
    assert!(PacketDecoder::is_readable(&decoder, &audio[9]));
    assert!(!PacketDecoder::is_readable(&decoder, &[]));
    assert!(!PacketDecoder::is_readable(&decoder, &[0xFD, 1, 2, 3]));
}

/// Deux flux mono (le premier auto-délimité) : chaque flux est reconstruit par sa propre
/// redondance ; un second flux illisible est masqué sans perturber le premier.
#[test]
fn multistream_fec_rebuilds_each_stream() {
    let packets = ogg_packets(FEC_MONO);
    let audio = &packets[2..];
    let header = header(2, 2, 0, &[0, 1], 0);
    let stream = |index: usize| [self_delimited(&audio[index]), audio[index].clone()].concat();
    let mut decoder = OpusDecoder::new(&header);
    let mut mono = OpusDecoder::new(&OpusHeader::parse_ogg(&packets[0]).unwrap());
    for index in 0..15 {
        assert_eq!(decoder.decode(&stream(index)), 960);
        mono.decode(&audio[index]);
    }
    // Paquet 15 perdu, reconstruit avec la redondance du paquet 16.
    assert_eq!(decoder.conceal_with_fec(960, &stream(16)), 960);
    mono.conceal_with_fec(960, &audio[16]);
    assert_eq!((decoder.recovered_frames(), mono.recovered_frames()), (2, 1));
    let block = decoder.block(960);
    let expected = mono.block(960);
    for channel in 0..2 {
        assert!(block.float_plane(channel).unwrap() == expected.float_plane(0).unwrap());
    }
    let mut broken = self_delimited(&audio[17]);
    broken.extend([0xFD, 1, 2, 3]);
    assert_eq!(decoder.conceal_with_fec(960, &broken), 960);
    assert_eq!(decoder.recovered_frames(), 3);
}

/// Paquets du premier flux d'un fichier Ogg (outil de test, sans contrôle des CRC).
fn ogg_packets(data: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut position = 0;
    let mut serial = None;
    while position + 27 <= data.len() && &data[position..position + 4] == b"OggS" {
        let segments = usize::from(data[position + 26]);
        let page_serial = &data[position + 14..position + 18];
        let lacing = &data[position + 27..(position + 27 + segments).min(data.len())];
        let mut body = position + 27 + segments;
        let own = *serial.get_or_insert(page_serial) == page_serial;
        for &size in lacing {
            let end = (body + usize::from(size)).min(data.len());
            if own {
                current.extend_from_slice(&data[body.min(end)..end]);
                if size < 255 {
                    packets.push(std::mem::take(&mut current));
                }
            }
            body = end;
        }
        position = body;
    }
    packets
}

/// Altérations aléatoires de vrais paquets (`OPUS_FUZZ_DIR` : dossier de fichiers .opus) :
/// aucune panique (à lancer aussi en debug pour les débordements), sortie finie.
#[test]
#[ignore = "fuzz long sur des fichiers externes : variable OPUS_FUZZ_DIR"]
fn fuzzed_real_packets_never_panic() {
    let directory = std::env::var("OPUS_FUZZ_DIR").expect("OPUS_FUZZ_DIR");
    let rounds: usize = std::env::var("OPUS_FUZZ_ROUNDS").ok().and_then(|value| value.parse().ok()).unwrap_or(3);
    let mut seed = 0x0BAD_5EEDu32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut decoded = 0usize;
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "opus") {
            continue;
        }
        let packets = ogg_packets(&std::fs::read(&path).unwrap());
        let Some(header) = packets.first().and_then(|head| OpusHeader::parse_ogg(head).ok()) else { continue };
        for _ in 0..rounds {
            let mut decoder = OpusDecoder::new(&header);
            for packet in packets.iter().skip(2) {
                let mut packet = packet.clone();
                match next() % 8 {
                    0 if !packet.is_empty() => {
                        let index = next() as usize % packet.len();
                        packet[index] ^= 1 << (next() % 8);
                    }
                    1 => packet.truncate(next() as usize % (packet.len() + 1)),
                    2 if !packet.is_empty() => {
                        for _ in 0..1 + next() % 8 {
                            let index = next() as usize % packet.len();
                            packet[index] = next() as u8;
                        }
                    }
                    3 if packet.len() > 1 => packet[0] = next() as u8,
                    _ => {}
                }
                if next() % 6 == 0 {
                    // Perte avant ce paquet (altéré ou non) : FEC de durée quelconque.
                    let frames = decoder.conceal_with_fec(next() as usize % 7000, &packet);
                    let block = decoder.block(frames);
                    for channel in 0..header.channels {
                        assert!(block.float_plane(channel).unwrap().iter().all(|value| value.is_finite()));
                    }
                }
                let frames = decoder.decode(&packet);
                decoded += frames;
                let block = decoder.block(frames);
                for channel in 0..header.channels {
                    assert!(
                        block.float_plane(channel).unwrap().iter().all(|value| value.is_finite()),
                        "{}",
                        path.display()
                    );
                }
            }
        }
    }
    assert!(decoded > 0);
}
