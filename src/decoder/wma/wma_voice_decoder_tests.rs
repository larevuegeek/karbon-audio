use super::*;
use crate::source::format::asf::AsfReader;
use std::fs::File;
use std::time::Instant;

/// Flux WMA Voice minimal : 8 kHz, post-filtre actif, arbre des types de trame valide.
fn stream(flags: u32, block_align: u16) -> AsfAudioStream {
    let mut extra = vec![0u8; 46];
    extra[18..22].copy_from_slice(&flags.to_le_bytes());
    // 17 types : trois codes par longueur (0 à 4), puis deux.
    let mut writer = BitCache {
        bytes: [0; SFRAME_CACHE_MAXSIZE],
        count: 0,
    };
    for n in 0..17u32 {
        writer.put(3, n / 3);
    }
    extra[22..22 + 7].copy_from_slice(&writer.bytes[..7]);
    AsfAudioStream {
        number: 1,
        format_tag: 0x000A,
        channels: 1,
        sample_rate: 8000,
        bytes_per_second: 1000,
        block_align,
        bits_per_sample: 16,
        extra,
        spread: None,
    }
}

#[test]
fn rejects_invalid_configurations() {
    let mut bad = stream(0x1A88CF, 300);
    bad.extra.truncate(40);
    assert!(WmaVoiceDecoder::new(&bad).is_err());
    // Force de débruitage 12 : refusée.
    assert!(WmaVoiceDecoder::new(&stream(12 << 2, 300)).is_err());
    let mut rate = stream(1, 300);
    rate.sample_rate = 48_000;
    assert!(WmaVoiceDecoder::new(&rate).is_err());
    assert!(WmaVoiceDecoder::new(&stream(1, 0)).is_err());
    assert!(WmaVoiceDecoder::new(&stream(0x1A88CF, 300)).is_ok());
}

#[test]
fn random_packets_never_panic() {
    for flags in [0x1A88CF, 0x5A998D & !0x1000, 0x1A80A7, 0] {
        let mut decoder = WmaVoiceDecoder::new(&stream(flags, 150)).unwrap();
        let mut state = 0x1234_5678u32;
        for round in 0..400 {
            let packet: Vec<u8> = (0..150)
                .map(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (state >> 16) as u8
                })
                .collect();
            let length = if round % 7 == 0 { 40 } else { 150 };
            let _ = decoder.decode(&packet[..length]);
            if round % 50 == 0 {
                decoder.reset();
            }
        }
        let _ = decoder.decode(&[]);
    }
}

#[test]
fn prng_stays_in_range() {
    for frame in [0, 1, 500, 0xFFFE] {
        for block in 0..8 {
            for size in [20, 40, 80, 160] {
                assert!(prng(frame, block, size) <= 1000 - size);
            }
        }
    }
}

/// Fichiers réels (`WMA_VOICE_DIR`) : décodage complet, puis paquets altérés sans panique,
/// et mesure de vitesse (meilleur de 10 passes).
#[test]
#[ignore = "Définir WMA_VOICE_DIR (fichiers wmavoice_*.wma)"]
fn real_files_decode_and_survive_corruption() {
    let directory = std::env::var("WMA_VOICE_DIR").unwrap();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let mut reader = AsfReader::open(Box::new(File::open(&path).unwrap())).unwrap();
        let stream = reader.header().audio.clone();
        let align = usize::from(stream.block_align);
        let mut packets = Vec::new();
        while let Some(object) = reader.next_object().unwrap() {
            packets.extend(object.data.chunks(align).map(<[u8]>::to_vec));
        }
        let mut best = f64::MAX;
        let mut total = 0;
        for _ in 0..10 {
            let mut decoder = WmaVoiceDecoder::new(&stream).unwrap();
            let started = Instant::now();
            total = 0;
            for packet in &packets {
                total += decoder.decode(packet).map_or(0, |block| block.frames);
            }
            total += decoder.decode(&[]).map_or(0, |block| block.frames);
            best = best.min(started.elapsed().as_secs_f64());
        }
        println!("{} : {total} échantillons, {:.2} ms", path.display(), best * 1000.0);
        let mut decoder = WmaVoiceDecoder::new(&stream).unwrap();
        let mut state = 99u32;
        for packet in &packets {
            let mut damaged = packet.clone();
            for _ in 0..3 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let bit = (state >> 8) as usize % (damaged.len() * 8);
                damaged[bit / 8] ^= 1 << (bit % 8);
            }
            let _ = decoder.decode(&damaged);
        }
        let _ = decoder.decode(&[]);
    }
}
