use super::alac_config::{AlacConfig, channel_map};
use super::alac_test_encoder::{TestPacket, TestRandom, TestStream, encode_packet, test_signal};
use super::*;
use crate::decoder::{PacketDecoder, SampleFormat};

/// Plans dans l'ordre ALAC, et attendus dans l'ordre de sortie (WAVE).
fn signals(stream: &TestStream, len: usize, seed: u64) -> (Vec<Vec<i32>>, Vec<Vec<i32>>) {
    let alac: Vec<Vec<i32>> = (0..stream.channels)
        .map(|channel| test_signal(len, stream.bit_depth, seed + u64::from(channel) * 31))
        .collect();
    let map = channel_map(stream.channels);
    let mut output = vec![Vec::new(); alac.len()];
    for (index, plane) in alac.iter().enumerate() {
        output[map[index]] = plane.clone();
    }
    (alac, output)
}

fn decode_planes(decoder: &mut AlacDecoder, packet: &[u8]) -> Vec<Vec<i32>> {
    let block = decoder.decode(packet).expect("paquet ALAC valide");
    (0..usize::from(block.spec.channels))
        .map(|channel| block.int_plane(channel).unwrap().to_vec())
        .collect()
}

/// Encode puis décode `len` échantillons ; vérifie l'égalité exacte (et avec Symphonia).
fn round_trip(stream: TestStream, options: &TestPacket, len: usize, seed: u64) {
    let (alac, expected) = signals(&stream, len, seed);
    let planes: Vec<&[i32]> = alac.iter().map(Vec::as_slice).collect();
    let packet = encode_packet(&stream, options, &planes);
    let mut decoder = AlacDecoder::new(&stream.cookie()).unwrap();
    assert_eq!(
        decoder.spec().format,
        SampleFormat::Int {
            bits: stream.bit_depth
        }
    );
    let decoded = decode_planes(&mut decoder, &packet);
    assert_eq!(decoded, expected, "{stream:?} {options:?}");
    #[cfg(feature = "compare-symphonia")]
    {
        // Symphonia s'écarte de la référence d'Apple pour l'ordre 31 et le mode 15 sans
        // coefficients : ces cas ne sont vérifiés que par l'aller-retour.
        if options.order != 31 && !(options.mode == 15 && options.order == 0) {
            assert_eq!(
                symphonia_decode(&stream, &packet),
                interleave(&decoded, stream.bit_depth)
            );
        }
    }
}

#[cfg(feature = "compare-symphonia")]
fn interleave(planes: &[Vec<i32>], bits: u8) -> Vec<i32> {
    let frames = planes.first().map_or(0, Vec::len);
    (0..frames)
        .flat_map(|frame| {
            planes
                .iter()
                .map(move |plane| plane[frame] << (32 - u32::from(bits)))
        })
        .collect()
}

#[cfg(feature = "compare-symphonia")]
fn symphonia_decode(stream: &TestStream, packet: &[u8]) -> Vec<i32> {
    use symphonia::core::codecs::audio::well_known::CODEC_ID_ALAC;
    use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
    use symphonia::core::packet::Packet;
    use symphonia::core::units::{Duration, Timestamp};
    let mut parameters = AudioCodecParameters::default();
    parameters.codec = CODEC_ID_ALAC;
    parameters.extra_data = Some(stream.cookie().into_boxed_slice());
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&parameters, &AudioDecoderOptions::default())
        .unwrap();
    let packet = Packet::new(0, Timestamp::new(0), Duration::new(0), packet.to_vec());
    let mut samples = Vec::new();
    decoder
        .decode(&packet)
        .unwrap()
        .copy_to_vec_interleaved(&mut samples);
    samples
}

#[test]
fn decodes_every_bit_depth_and_channel_count() {
    for bit_depth in [16, 20, 24, 32] {
        for channels in 1..=8 {
            // 32 bits en paire : un octet décalé ramène la largeur codée sous 33 bits.
            let shift_bytes = if bit_depth == 32 { 2 } else { 0 };
            let options = TestPacket {
                shift_bytes,
                ..TestPacket::default()
            };
            round_trip(
                TestStream::new(bit_depth, channels, 4096),
                &options,
                4096,
                u64::from(channels),
            );
        }
    }
}

#[test]
fn decodes_prediction_variants() {
    let stream = TestStream::new(16, 2, 4096);
    for (mode, order) in [
        (0, 0),
        (0, 1),
        (0, 4),
        (0, 5),
        (0, 8),
        (0, 12),
        (0, 30),
        (0, 31),
        (15, 0),
        (15, 4),
        (15, 8),
        (15, 31),
    ] {
        for den_shift in [0, 9, 15] {
            let options = TestPacket {
                mode,
                order,
                den_shift,
                ..TestPacket::default()
            };
            round_trip(stream, &options, 4096, 7);
        }
    }
}

#[test]
fn decodes_mixing_shift_escape_and_partial_frames() {
    let stream = TestStream::new(24, 2, 4096);
    for (mix_bits, mix_weight) in [(0, 0), (1, 1), (2, 2), (4, -3), (31, 1)] {
        let options = TestPacket {
            mix_bits,
            mix_weight,
            ..TestPacket::default()
        };
        round_trip(stream, &options, 4096, 3);
    }
    for shift_bytes in [1, 2] {
        round_trip(
            stream,
            &TestPacket {
                shift_bytes,
                ..TestPacket::default()
            },
            4096,
            5,
        );
    }
    round_trip(
        stream,
        &TestPacket {
            escape: true,
            ..TestPacket::default()
        },
        4096,
        9,
    );
    round_trip(
        stream,
        &TestPacket {
            extra_elements: true,
            ..TestPacket::default()
        },
        4096,
        11,
    );
    // Trames partielles, dont des longueurs inférieures à l'ordre de prédiction.
    for len in [0, 1, 2, 5, 9, 1000, 4095] {
        round_trip(stream, &TestPacket::default(), len, 13);
        round_trip(
            stream,
            &TestPacket {
                partial: true,
                order: 8,
                ..TestPacket::default()
            },
            len,
            13,
        );
    }
    round_trip(
        TestStream::new(20, 1, 4096),
        &TestPacket {
            escape: true,
            ..TestPacket::default()
        },
        777,
        2,
    );
    round_trip(
        TestStream::new(32, 1, 4096),
        &TestPacket {
            escape: true,
            ..TestPacket::default()
        },
        4096,
        4,
    );
    round_trip(
        TestStream::new(32, 1, 4096),
        &TestPacket::default(),
        4096,
        4,
    );
}

#[test]
fn decodes_small_rice_limits() {
    for kb in [1, 2, 5] {
        let stream = TestStream {
            kb,
            ..TestStream::new(16, 2, 1024)
        };
        round_trip(stream, &TestPacket::default(), 1024, 21);
    }
}

#[test]
fn maps_multichannel_order_to_wave_layout() {
    // 5.1 ALAC : C L R Ls Rs LFE → sortie L R C LFE Ls Rs.
    assert_eq!(channel_map(6), &[2, 0, 1, 4, 5, 3]);
    let stream = TestStream::new(16, 6, 64);
    let alac: Vec<Vec<i32>> = (0..6)
        .map(|channel| vec![100 * (channel + 1); 64])
        .collect();
    let planes: Vec<&[i32]> = alac.iter().map(Vec::as_slice).collect();
    let packet = encode_packet(&stream, &TestPacket::default(), &planes);
    let decoded = decode_planes(&mut AlacDecoder::new(&stream.cookie()).unwrap(), &packet);
    let firsts: Vec<i32> = decoded.iter().map(|plane| plane[0]).collect();
    assert_eq!(firsts, [200, 300, 100, 600, 400, 500]);
}

#[test]
fn parses_cookie_forms_and_rejects_invalid_ones() {
    let stream = TestStream::new(24, 2, 4096);
    let cookie = stream.cookie();
    let config = AlacConfig::parse(&cookie).unwrap();
    assert_eq!(
        (
            config.frame_length,
            config.bit_depth,
            config.channels,
            config.sample_rate
        ),
        (4096, 24, 2, 44_100)
    );
    // Forme QuickTime : en-têtes frma puis alac (avec version), et canal `chan` final.
    let mut quicktime = vec![0, 0, 0, 12, b'f', b'r', b'm', b'a', b'a', b'l', b'a', b'c'];
    quicktime.extend_from_slice(&[0, 0, 0, 36, b'a', b'l', b'a', b'c', 0, 0, 0, 0]);
    quicktime.extend_from_slice(&cookie);
    quicktime.extend_from_slice(&[
        0, 0, 0, 24, b'c', b'h', b'a', b'n', 0, 0, 0, 0, 0, 0x65, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    assert_eq!(AlacConfig::parse(&quicktime).unwrap(), config);

    let invalid = |offset: usize, value: u8| {
        let mut bytes = cookie.clone();
        bytes[offset] = value;
        AlacConfig::parse(&bytes).is_err()
    };
    assert!(AlacConfig::parse(&cookie[..23]).is_err());
    assert!(invalid(4, 1)); // version
    assert!(invalid(5, 0)); // profondeur
    assert!(invalid(5, 33));
    assert!(invalid(9, 0)); // canaux
    assert!(invalid(9, 9));
    assert!(invalid(0, 0xFF)); // longueur de trame
    let mut zero_rate = cookie.clone();
    zero_rate[20..24].fill(0);
    assert!(AlacConfig::parse(&zero_rate).is_err());
}

#[test]
fn survives_corrupted_packets() {
    let stream = TestStream::new(16, 2, 4096);
    let (alac, _) = signals(&stream, 4096, 1);
    let planes: Vec<&[i32]> = alac.iter().map(Vec::as_slice).collect();
    let packet = encode_packet(&stream, &TestPacket::default(), &planes);
    let mut decoder = AlacDecoder::new(&stream.cookie()).unwrap();
    let mut random = TestRandom(0x1234_5678);
    for round in 0..2000 {
        let mut damaged = packet.clone();
        match round % 3 {
            0 => damaged.truncate(random.next() as usize % packet.len()),
            1 => {
                for _ in 0..4 {
                    let at = random.next() as usize % damaged.len();
                    damaged[at] ^= 1 << (random.next() % 8);
                }
            }
            _ => {
                damaged = (0..random.next() % 64)
                    .map(|_| random.next() as u8)
                    .collect()
            }
        }
        if let Ok(block) = decoder.decode(&damaged) {
            assert!(block.frames <= 4096);
        }
    }
    // Le décodeur reste utilisable après des erreurs.
    assert_eq!(decoder.decode(&packet).unwrap().frames, 4096);
}

#[test]
#[ignore = "mesure locale : ALAC_FILE=<fichier .m4a>"]
fn profile_local_file() {
    use crate::source::format::mpeg4::{Mpeg4Codec, Mpeg4Reader};
    use std::time::Instant;
    let path = std::env::var("ALAC_FILE").unwrap();
    let mut reader = Mpeg4Reader::open(Box::new(std::fs::File::open(&path).unwrap())).unwrap();
    let Mpeg4Codec::Alac { cookie } = reader.track().codec.clone() else {
        panic!("piste non ALAC");
    };
    let mut decoder = AlacDecoder::new(&cookie).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push(packet.data.to_vec());
    }
    let mut best = f64::MAX;
    for _ in 0..12 {
        let started = Instant::now();
        for packet in &packets {
            decoder.decode(packet).unwrap();
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    eprintln!("maison : {:.1} ms", best * 1000.0);
    #[cfg(feature = "compare-symphonia")]
    {
        use symphonia::core::codecs::audio::well_known::CODEC_ID_ALAC;
        use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
        use symphonia::core::packet::Packet;
        use symphonia::core::units::{Duration, Timestamp};
        let mut parameters = AudioCodecParameters::default();
        parameters.codec = CODEC_ID_ALAC;
        parameters.extra_data = Some(cookie.into_boxed_slice());
        let mut theirs = symphonia::default::get_codecs()
            .make_audio_decoder(&parameters, &AudioDecoderOptions::default())
            .unwrap();
        let packets: Vec<Packet> = packets
            .into_iter()
            .map(|data| Packet::new(0, Timestamp::new(0), Duration::new(0), data))
            .collect();
        let mut best = f64::MAX;
        for _ in 0..12 {
            let started = Instant::now();
            for packet in &packets {
                theirs.decode(packet).unwrap();
            }
            best = best.min(started.elapsed().as_secs_f64());
        }
        eprintln!("Symphonia : {:.1} ms", best * 1000.0);
    }
}
