use super::*;

/// Écriture MSB de champs de bits, pour fabriquer des paquets.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn put(&mut self, count: u32, value: u32) {
        for index in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if (value >> index) & 1 != 0 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
    }
}

/// Flux stéréo à 44,1 kHz : une seule tuile par trame (2048 échantillons), sans préfixe.
fn test_stream(bits: u16, block_align: u16) -> AsfAudioStream {
    let mut extra = vec![0u8; 18];
    extra[0..2].copy_from_slice(&bits.to_le_bytes());
    extra[2] = 3; // Masque : avant gauche et droit.
    AsfAudioStream {
        number: 1,
        format_tag: 0x0163,
        channels: 2,
        sample_rate: 44_100,
        bytes_per_second: 200_000,
        block_align,
        bits_per_sample: bits,
        extra,
        spread: None,
    }
}

/// Trame en tuile PCM brute : `samples[canal][i]` sur `bits` bits.
fn raw_frame(writer: &mut BitWriter, samples: &[Vec<i32>], bits: u32, more: bool) {
    writer.put(1, 1); // Découpage aligné : une tuile pour tous les canaux.
    writer.put(1, 0); // Pas de retrait.
    writer.put(1, 1); // Tuile repère.
    writer.put(1, 0); // Pas de codage arithmétique.
    writer.put(3, 0); // Ni filtre AC, ni décorrélation, ni MCLMS.
    writer.put(1, 0); // Coefficients LMS non transmis.
    for _ in 0..2 {
        writer.put(3, 0); // Un filtre…
        writer.put(7, 0); // …d'ordre 8…
        writer.put(4, 0); // …sans mise à l'échelle.
    }
    writer.put(3, 0); // Moyenne glissante.
    writer.put(8, 0); // Pas de quantification.
    writer.put(1, 1); // Tuile PCM brute.
    writer.put(1, 0); // Sans bits de remplissage.
    for plane in samples {
        for &value in plane {
            writer.put(bits, value as u32 & ((1u64 << bits) - 1) as u32);
        }
    }
    writer.put(1, u32::from(more));
}

/// En-tête de paquet : numéro, bits terminant la trame précédente.
fn packet_header(writer: &mut BitWriter, sequence: u32, previous_bits: u32, log2_frame_size: u32) {
    writer.put(4, sequence);
    writer.put(2, 0);
    writer.put(log2_frame_size, previous_bits);
}

fn signal(channel: usize, bits: u32) -> Vec<i32> {
    let amplitude = (1i64 << (bits - 1)) - 1;
    (0..2048)
        .map(|i| (((i * 7919 + channel * 104_729) as i64 % (2 * amplitude + 1)) - amplitude) as i32)
        .collect()
}

#[test]
fn decodes_raw_pcm_frames_one_packet_late() {
    for bits in [16u32, 24] {
        let block_align = 2048 * 2 * bits as usize / 8 + 64;
        let stream = test_stream(bits as u16, block_align as u16);
        let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
        let log2_frame_size = log2(block_align as u32) + 4;
        let samples = vec![signal(0, bits), signal(1, bits)];

        // Paquet 1 : une trame entière, gardée en réserve faute de préfixe de longueur.
        let mut first = BitWriter::default();
        packet_header(&mut first, 0, 0, log2_frame_size);
        raw_frame(&mut first, &samples, bits, false);
        first.bytes.resize(block_align, 0);
        assert_eq!(decoder.decode(&first.bytes).unwrap().frames, 0);

        // Paquet 2 : la trame en réserve est décodée.
        let mut second = BitWriter::default();
        packet_header(&mut second, 1, 0, log2_frame_size);
        second.bytes.resize(block_align, 0);
        let block = decoder.decode(&second.bytes).unwrap();
        assert_eq!(block.frames, 2048);
        assert_eq!(block.spec.format, SampleFormat::Int { bits: bits as u8 });
        for (channel, expected) in samples.iter().enumerate() {
            assert_eq!(block.int_plane(channel).unwrap(), &expected[..], "{bits} bits");
        }
        // Fin du flux : le reste du paquet (zéros) forme des trames complètes, comme FFmpeg.
        assert_eq!(decoder.decode(&[]).unwrap().frames % 2048, 0);
    }
}

#[test]
fn reset_waits_for_a_new_packet_header() {
    let block_align = 2048 * 4 + 64;
    let stream = test_stream(16, block_align as u16);
    let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
    let log2_frame_size = log2(block_align as u32) + 4;
    let samples = vec![signal(0, 16), signal(1, 16)];
    let mut packet = BitWriter::default();
    packet_header(&mut packet, 0, 0, log2_frame_size);
    raw_frame(&mut packet, &samples, 16, false);
    packet.bytes.resize(block_align, 0);
    decoder.decode(&packet.bytes).unwrap();
    decoder.reset();
    // Après `reset`, la réserve est vide : le paquet suivant ne rend rien de l'ancien.
    let mut next = BitWriter::default();
    packet_header(&mut next, 1, 0, log2_frame_size);
    next.bytes.resize(block_align, 0);
    assert_eq!(decoder.decode(&next.bytes).unwrap().frames, 0);
}

#[test]
fn checked_reader_stops_eight_bits_past_the_end() {
    let data = [0xFFu8, 0x00, 0xAA, 0x55, 0x12, 0x34];
    let mut bits = Bits {
        data: &data,
        pos: 0,
        size: 12,
    };
    assert_eq!(bits.read(8), 0xFF);
    assert_eq!(bits.read(16), 0x00AA);
    // Position bornée à 12 + 8 bits : les lectures suivantes relisent le même endroit.
    assert_eq!(bits.pos, 20);
    assert_eq!(bits.read(4), 0xA);
    assert_eq!(bits.pos, 20);
    assert_eq!(bits.remaining(), -8);
    assert_eq!(bits.signed(4), -6);
    // Lecture longue en deux moitiés, et zéros au-delà de la tranche.
    let mut long = Bits {
        data: &data,
        pos: 0,
        size: 48,
    };
    assert_eq!(long.read(32), 0xFF00_AA55);
    assert_eq!(long.read(32), 0x1234_0000);
}

#[test]
fn reservoir_copies_unaligned_bits() {
    let stream = test_stream(16, 64);
    let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
    let data = [0b1011_0011u8, 0xC3, 0x5A, 0xFF];
    let mut bits = Bits {
        data: &data,
        pos: 3,
        size: 32,
    };
    // Sans ajout : copie depuis l'octet courant, décalage de trame conservé.
    decoder.save_bits(&mut bits, 13, false);
    assert_eq!((decoder.frame_offset, decoder.num_saved_bits, bits.pos), (3, 16, 16));
    assert_eq!(&decoder.frame_data[..2], &[0b1011_0011, 0xC3]);
    // Ajout de 5 bits non alignés côté écriture.
    let mut more = Bits {
        data: &data,
        pos: 16,
        size: 32,
    };
    decoder.put_bits = 17;
    decoder.save_bits(&mut more, 5, true);
    assert_eq!(decoder.num_saved_bits, 21);
    assert_eq!(decoder.frame_data[2], 0b0010_1100);
    assert_eq!((decoder.gb_pos, decoder.gb_size), (3, 21));
}

#[test]
fn rejects_invalid_configurations() {
    let mut stream = test_stream(16, 1000);
    stream.extra.truncate(10);
    assert!(WmaLosslessDecoder::new(&stream).is_err());
    let mut stream = test_stream(20, 1000);
    stream.extra[0] = 20;
    assert!(WmaLosslessDecoder::new(&stream).is_err());
    let stream = test_stream(16, 0);
    assert!(WmaLosslessDecoder::new(&stream).is_err());
}

/// Données arbitraires : jamais de panique, quelle que soit la taille des paquets.
#[test]
fn survives_random_packets() {
    let mut seed: u64 = 0x1234_5678_9ABC_DEF0;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as u32
    };
    for (bits, flags) in [(16u16, 0x0021u16), (24, 0x01A1), (16, 0x0058), (24, 0x00C0)] {
        let mut stream = test_stream(bits, 1500);
        stream.extra[14..16].copy_from_slice(&flags.to_le_bytes());
        let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
        let mut counter = WmaLosslessDecoder::new(&stream).unwrap();
        for round in 0..300 {
            let length = match round % 4 {
                0 => 1500,
                1 => (next() % 1500) as usize,
                _ => 1 + (next() % 40) as usize,
            };
            let mut packet: Vec<u8> = (0..length).map(|_| next() as u8).collect();
            if round % 7 == 0 {
                // En-tête plausible : numéro de séquence suivant, quelques bits de trame.
                if let Some(first) = packet.first_mut() {
                    *first = ((round as u8 & 0xF) << 4) | (*first & 0x03);
                }
            }
            let decoded = decoder.decode(&packet).map(|block| block.frames as u64).ok();
            // Le comptage suit le décodage, même sur des données abîmées (sans `reset`).
            let counted = counter.count_packet(&packet);
            if round < 49 {
                assert_eq!(counted, decoded);
            }
            if round % 50 == 49 {
                decoder.reset();
            }
        }
        let _ = decoder.decode(&[]);
    }
}

/// Fichiers réels abîmés (bits inversés, troncatures) : `WMA_LOSSLESS_DIR=<dossier>`.
#[test]
#[ignore]
fn fuzz_real_files() {
    let Ok(dir) = std::env::var("WMA_LOSSLESS_DIR") else {
        return;
    };
    let mut seed: u64 = 42;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let original = std::fs::read(&path).unwrap();
        for round in 0..40 {
            let mut data = original.clone();
            let flips = 1 + next() % 200;
            for _ in 0..flips {
                let at = 6000 + next() % (data.len().saturating_sub(6000).max(1));
                if at < data.len() {
                    data[at] ^= 1 << (next() % 8);
                }
            }
            if round % 5 == 0 {
                data.truncate(6000 + next() % data.len().max(1));
            }
            let Ok(mut decoder) = crate::decoder::wma::WmaDecoder::from_source(
                Box::new(std::io::Cursor::new(data)),
                crate::decoder::DecoderOptions::default(),
            ) else {
                continue;
            };
            let mut guard = 0;
            while let Ok(Some(_)) = crate::decoder::AudioDecoder::next_block(&mut decoder) {
                guard += 1;
                assert!(guard < 1_000_000);
            }
        }
        println!("{} : ok", path.display());
    }
}

/// Paquets d'un flux synthétique : trames PCM brutes à cheval sur les paquets.
fn synthetic_packets(bits: u32, frames: usize, block_align: usize) -> Vec<Vec<u8>> {
    let log2_frame_size = log2(block_align as u32) + 4;
    let mut stream = BitWriter::default();
    for index in 0..frames {
        let samples = vec![signal(index, bits), signal(index + 7, bits)];
        raw_frame(&mut stream, &samples, bits, index + 1 < frames);
    }
    // Découpage en paquets : en-tête, puis bits du flux ; le champ « bits de la trame
    // précédente » vaut 0 (une trame ne commence jamais avant la fin du paquet).
    let payload_bits = block_align * 8 - 6 - log2_frame_size as usize;
    let mut packets = Vec::new();
    let mut position = 0;
    let mut sequence = 0;
    while position < stream.bits {
        let mut packet = BitWriter::default();
        packet_header(&mut packet, sequence & 0xF, 0, log2_frame_size);
        for bit in position..(position + payload_bits).min(stream.bits) {
            let value = (stream.bytes[bit / 8] >> (7 - bit % 8)) & 1;
            packet.put(1, u32::from(value));
        }
        packet.bytes.resize(block_align, 0);
        packets.push(packet.bytes);
        position += payload_bits;
        sequence += 1;
    }
    packets
}

#[test]
fn counting_matches_decoding_per_packet() {
    for bits in [16u32, 24] {
        let block_align = 3000;
        let stream = test_stream(bits as u16, block_align as u16);
        let packets = synthetic_packets(bits, 9, block_align);
        let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
        let mut counter = WmaLosslessDecoder::new(&stream).unwrap();
        let mut total = 0;
        for packet in packets.iter().map(Vec::as_slice).chain([&[][..]]) {
            let decoded = decoder.decode(packet).unwrap().frames as u64;
            assert_eq!(counter.count_packet(packet), Some(decoded));
            total += decoded;
        }
        assert!(total > 0);
    }
}

fn lossless_files() -> Vec<std::path::PathBuf> {
    let Ok(dir) = std::env::var("WMA_LOSSLESS_DIR") else {
        return Vec::new();
    };
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

/// Paquets (`block_align` au plus) des objets d'un fichier, comme `WmaDecoder` les transmet.
fn file_packets(path: &std::path::Path) -> Option<(AsfAudioStream, Vec<Vec<u8>>)> {
    use crate::source::format::asf::AsfReader;
    let mut reader = AsfReader::open(Box::new(std::fs::File::open(path).ok()?)).ok()?;
    let stream = reader.header().audio.clone();
    if stream.format_tag != 0x0163 {
        return None;
    }
    let mut packets = Vec::new();
    while let Some(object) = reader.next_object().unwrap() {
        packets.extend(object.data.chunks(usize::from(stream.block_align)).map(<[u8]>::to_vec));
    }
    Some((stream, packets))
}

/// Fichiers réels (`WMA_LOSSLESS_DIR=<dossier>`) : comptes égaux par paquet, et vitesses.
#[test]
#[ignore]
fn counting_matches_decoding_on_real_files() {
    for path in lossless_files() {
        let Some((stream, packets)) = file_packets(&path) else { continue };
        let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
        let mut counter = WmaLosslessDecoder::new(&stream).unwrap();
        let mut decoded = Vec::new();
        let start = std::time::Instant::now();
        for packet in packets.iter().map(Vec::as_slice).chain([&[][..]]) {
            decoded.push(decoder.decode(packet).unwrap().frames as u64);
        }
        let decode_time = start.elapsed();
        let start = std::time::Instant::now();
        let counted: Vec<u64> = packets
            .iter()
            .map(Vec::as_slice)
            .chain([&[][..]])
            .map(|packet| counter.count_packet(packet).unwrap())
            .collect();
        let count_time = start.elapsed();
        assert_eq!(counted, decoded, "{}", path.display());
        println!(
            "{} : {} paquets, {} échantillons, décodage {decode_time:?}, comptage {count_time:?}",
            path.display(),
            packets.len(),
            decoded.iter().sum::<u64>()
        );
    }
}

/// Après `reset` au paquet k, sortie de chaque paquet comparée à celle du décodage continu.
#[test]
#[ignore]
fn output_after_reset_versus_continuous() {
    for path in lossless_files() {
        let Some((stream, packets)) = file_packets(&path) else { continue };
        let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
        let continuous: Vec<Vec<i32>> = packets
            .iter()
            .map(|packet| decoder.decode(packet).unwrap().int_plane(0).unwrap().to_vec())
            .collect();
        let mut tally = std::collections::BTreeMap::new();
        for k in 0..packets.len() {
            let mut decoder = WmaLosslessDecoder::new(&stream).unwrap();
            if k > 0 {
                decoder.decode(&packets[k - 1]).unwrap();
            }
            decoder.reset();
            for index in k..(k + 8).min(packets.len()) {
                let block = decoder.decode(&packets[index]).unwrap();
                let out = block.int_plane(0).unwrap();
                let reference = &continuous[index];
                let kind = if out.is_empty() {
                    "vide"
                } else if out == &reference[..] {
                    "identique"
                } else if reference.starts_with(out) {
                    "préfixe"
                } else if reference.ends_with(out) {
                    "suffixe"
                } else {
                    "autre"
                };
                *tally.entry(kind).or_insert(0) += 1;
            }
        }
        println!("{} : {tally:?}", path.display());
    }
}
