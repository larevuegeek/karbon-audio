use super::*;

/// Flux à 44,1 kHz, 16 bits : masque de canaux WAVE et drapeaux de décodage (0x40 : préfixe
/// de longueur, bits 3-5 : log2 du nombre maximal de sous-trames, 0x80 : compression).
fn stream(channels: u16, mask: u32, flags: u16, block_align: u16) -> AsfAudioStream {
    let mut extra = vec![0u8; 18];
    extra[0..2].copy_from_slice(&16u16.to_le_bytes());
    extra[2..6].copy_from_slice(&mask.to_le_bytes());
    extra[14..16].copy_from_slice(&flags.to_le_bytes());
    AsfAudioStream {
        number: 1,
        format_tag: 0x0162,
        channels,
        sample_rate: 44_100,
        bytes_per_second: 24_000,
        block_align,
        bits_per_sample: 16,
        extra,
        spread: None,
    }
}

/// Code canonique (attribué dans l'ordre de la liste) de chaque entrée `(symbole, longueur)`.
fn canonical(entries: &[(u32, u8)]) -> Vec<(u32, u32, u8)> {
    let mut next: u64 = 0;
    entries
        .iter()
        .map(|&(symbol, length)| {
            let code = (next >> (32 - u32::from(length))) as u32;
            next += 1u64 << (32 - u32::from(length));
            (symbol, code, length)
        })
        .collect()
}

#[test]
fn code_tables_are_complete_and_decode_every_symbol() {
    let zip = |symbols: &[u16], lengths: &[u8]| -> Vec<(u32, u8)> {
        symbols.iter().zip(lengths).map(|(&s, &l)| (u32::from(s), l)).collect()
    };
    let codes = codes();
    let tables: [(&Vlc, Vec<(u32, u8)>); 7] = [
        (&codes.scale, SCALE_LENGTHS.to_vec()),
        (&codes.scale_rl, SCALE_RL_LENGTHS.to_vec()),
        (&codes.coef[0], zip(&COEF0_SYMS, &COEF0_LENS)),
        (&codes.coef[1], COEF1_LENGTHS.to_vec()),
        (&codes.vec4, zip(&VEC4_SYMS, &VEC4_LENS)),
        (&codes.vec2, VEC2_LENGTHS.to_vec()),
        (&codes.vec1, VEC1_LENGTHS.to_vec()),
    ];
    for (vlc, entries) in tables {
        // Codes préfixes complets : la somme de Kraft vaut exactement 1.
        let kraft: u64 = entries.iter().map(|&(_, length)| 1u64 << (32 - u32::from(length))).sum();
        assert_eq!(kraft, 1 << 32);
        for (symbol, code, length) in canonical(&entries) {
            let word = (u64::from(code) << (64 - u32::from(length))).to_be_bytes();
            let mut reader = BitReader::new(&word);
            assert_eq!(vlc.decode(&mut reader).unwrap(), symbol);
            assert_eq!(reader.position(), usize::from(length));
        }
    }
    // Tables de course/niveau alignées sur les symboles.
    assert_eq!(COEF0_RUN.len(), COEF0_LENS.len());
    assert_eq!(COEF1_RUN.len(), COEF1_LENGTHS.len());
}

#[test]
fn band_layout_covers_each_subframe_size() {
    let decoder = WmaProDecoder::new(&stream(2, 3, 0xD8, 4096)).unwrap();
    assert_eq!(decoder.samples_per_frame, 2048);
    for size in 0..=3 {
        let length = 2048 >> size;
        let bands = decoder.num_sfb[size];
        let offsets = &decoder.sfb_offsets[size][..=bands];
        assert_eq!(offsets[0], 0);
        assert_eq!(offsets[bands], length);
        assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));
    }
}

#[test]
fn rejects_invalid_configurations() {
    let mut short = stream(2, 3, 0x58, 4096);
    short.extra.truncate(10);
    assert!(WmaProDecoder::new(&short).is_err());
    // Plus de canaux dans le masque que dans le flux.
    assert!(WmaProDecoder::new(&stream(2, 0x3F, 0x58, 4096)).is_err());
    // Sous-trames de moins de 64 échantillons, puis plus de 32 sous-trames.
    let mut tiny = stream(2, 3, 0x28, 4096);
    tiny.sample_rate = 8_000;
    assert!(WmaProDecoder::new(&tiny).is_err());
    assert!(WmaProDecoder::new(&stream(2, 3, 0x38, 4096)).is_err());
    assert!(WmaProDecoder::new(&stream(2, 3, 0x58, 0)).is_err());
}

/// Générateur pseudo-aléatoire déterministe (xorshift).
fn noise(seed: &mut u64) -> u8 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed >> 24) as u8
}

#[test]
fn corrupt_packets_never_panic() {
    let configs = [
        stream(2, 3, 0xD8, 2048),
        stream(6, 0x3F, 0x58, 4096),
        stream(1, 4, 0x60, 1024),
        stream(2, 3, 0x90, 1500),
    ];
    let mut seed = 0x1234_5678_9ABC_DEF0u64;
    for config in configs {
        let mut decoder = WmaProDecoder::new(&config).unwrap();
        let size = usize::from(config.block_align);
        let mut packet = vec![0u8; size];
        for round in 0..300 {
            for (index, byte) in packet.iter_mut().enumerate() {
                // Séquence de paquets cohérente pour atteindre le décodage des trames.
                *byte = if index == 0 { ((round as u8 & 0xF) << 4) | (noise(&mut seed) & 3) } else { noise(&mut seed) };
            }
            if round % 50 == 0 {
                decoder.reset();
            }
            if let Ok(block) = decoder.decode(&packet) {
                assert!(block.frames <= block.float_plane(0).map_or(0, |plane| plane.len()) || block.frames == 0);
            }
            let _ = decoder.decode(&packet[..size / 2]);
        }
        assert_eq!(decoder.decode(&[]).unwrap().frames, 0);
    }
}

/// Paquets réels (corpus public, s'il est téléchargé) altérés octet par octet.
#[test]
fn mutated_real_packets_never_panic() {
    use crate::source::format::asf::AsfReader;
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/audio-corpus/files/mutagen/tests/data/silence-2.wma");
    let Ok(file) = std::fs::File::open(&path) else {
        return;
    };
    let mut reader = AsfReader::open(Box::new(file)).unwrap();
    let stream = reader.header().audio.clone();
    let size = usize::from(stream.block_align);
    let mut packets = Vec::new();
    while let Some(object) = reader.next_object().unwrap() {
        packets.extend(object.data.chunks_exact(size).map(<[u8]>::to_vec));
    }
    assert!(!packets.is_empty());
    // Trames annoncées par les champs de longueur : celles que le décodage continu rend (la
    // première n'est pas rendue, la dernière peut être découpée).
    let mut decoder = WmaProDecoder::new(&stream).unwrap();
    let (mut announced, mut decoded) = (0, 0);
    for (index, packet) in packets.iter().enumerate() {
        let frames = decoder.packet_frames(packet).unwrap() as usize * 2048;
        let output = decoder.decode(packet).unwrap().frames;
        if index == 0 {
            assert_eq!(output, frames - 2048);
        }
        announced += frames;
        decoded += output;
    }
    assert!(decoded + 2048 <= announced && decoded + 2 * 2048 > announced);
    let mut seed = 0x0BAD_5EED_u64;
    for round in 0..20 {
        let mut decoder = WmaProDecoder::new(&stream).unwrap();
        for packet in &packets {
            let mut packet = packet.clone();
            for _ in 0..1 + round % 4 {
                let at = usize::from(noise(&mut seed)) * usize::from(noise(&mut seed)) % size;
                packet[at] ^= 1 << (noise(&mut seed) % 8);
            }
            let _ = decoder.decode(&packet);
        }
        let _ = decoder.decode(&[]);
    }
}
