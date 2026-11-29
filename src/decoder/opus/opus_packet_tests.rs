use super::*;

#[test]
fn toc_gives_mode_bandwidth_duration_and_channels() {
    let cases = [
        (0u8, OpusMode::Silk, OpusBandwidth::Narrow, 480),
        (3 << 3, OpusMode::Silk, OpusBandwidth::Narrow, 2880),
        (5 << 3, OpusMode::Silk, OpusBandwidth::Medium, 960),
        (10 << 3, OpusMode::Silk, OpusBandwidth::Wide, 1920),
        (12 << 3, OpusMode::Hybrid, OpusBandwidth::SuperWide, 480),
        (15 << 3, OpusMode::Hybrid, OpusBandwidth::Full, 960),
        (16 << 3, OpusMode::Celt, OpusBandwidth::Narrow, 120),
        (21 << 3, OpusMode::Celt, OpusBandwidth::Wide, 240),
        (26 << 3, OpusMode::Celt, OpusBandwidth::SuperWide, 480),
        (31 << 3, OpusMode::Celt, OpusBandwidth::Full, 960),
    ];
    for (toc, mode, bandwidth, frame_size) in cases {
        let parsed = OpusToc::parse(toc | 4);
        assert_eq!(
            (parsed.mode, parsed.bandwidth, parsed.frame_size, parsed.stereo),
            (mode, bandwidth, frame_size, true)
        );
        assert!(!OpusToc::parse(toc).stereo);
    }
}

#[test]
fn splits_frames_of_codes_zero_to_three() {
    let frames = parse_packet(&[0xF8, 1, 2, 3], false).unwrap();
    assert_eq!((frames.count, frames.offsets[0], frames.sizes[0], frames.packet_len), (1, 1, 3, 4));
    // Code 1 : deux trames de même taille ; taille impaire refusée.
    let frames = parse_packet(&[0xF9, 1, 2, 3, 4], false).unwrap();
    assert_eq!((frames.count, frames.sizes[0], frames.sizes[1], frames.offsets[1]), (2, 2, 2, 3));
    assert!(parse_packet(&[0xF9, 1, 2, 3], false).is_none());
    // Code 2 : taille de la première trame sur un octet.
    let frames = parse_packet(&[0xFA, 1, 9, 8, 7], false).unwrap();
    assert_eq!((frames.sizes[0], frames.sizes[1], frames.offsets[1]), (1, 2, 3));
    // Taille sur deux octets : 252 + 4 × 1 = 256.
    let mut packet = vec![0xFA, 252, 1];
    packet.extend(vec![0; 256 + 5]);
    let frames = parse_packet(&packet, false).unwrap();
    assert_eq!((frames.sizes[0], frames.sizes[1]), (256, 5));
    // Code 3 CBR avec bourrage : 3 trames de 2 octets, 4 octets de bourrage.
    let frames = parse_packet(&[0xFB, 0x43, 4, 1, 1, 2, 2, 3, 3, 0, 0, 0, 0], false).unwrap();
    assert_eq!((frames.count, frames.sizes[2], frames.offsets[2], frames.packet_len), (3, 2, 7, 9));
    // Code 3 VBR : tailles explicites sauf la dernière.
    let frames = parse_packet(&[0xFB, 0x82, 1, 5, 6, 6], false).unwrap();
    assert_eq!((frames.sizes[0], frames.sizes[1]), (1, 2));
    // Plus de 120 ms et nombre de trames nul refusés.
    assert!(parse_packet(&[0x1B, 0x03, 0, 0, 0], false).is_none());
    assert!(parse_packet(&[0xFB, 0x00], false).is_none());
}

#[test]
fn self_delimited_packets_announce_their_last_frame() {
    // Code 0 auto-délimité : taille 2 puis la trame, suivie du paquet suivant.
    let frames = parse_packet(&[0xF8, 2, 7, 7, 0xAA, 0xBB], true).unwrap();
    assert_eq!((frames.sizes[0], frames.packet_len), (2, 4));
    // Code 1 auto-délimité : la taille vaut pour les deux trames.
    let frames = parse_packet(&[0xF9, 1, 5, 6, 0xAA], true).unwrap();
    assert_eq!((frames.sizes[0], frames.sizes[1], frames.packet_len), (1, 1, 4));
    assert!(parse_packet(&[0xF8, 9, 1], true).is_none());
}

#[test]
fn duration_without_decoding() {
    assert_eq!(packet_duration(&[0xF8, 0]), 960);
    assert_eq!(packet_duration(&[0x1A, 0]), 5760);
    assert_eq!(packet_duration(&[0xFB, 6]), 5760);
    assert_eq!(packet_duration(&[0xFB, 7]), 0);
    assert_eq!(packet_duration(&[0xFB]), 0);
    assert_eq!(packet_duration(&[]), 0);
}

#[test]
fn never_panics_on_random_packets() {
    let mut seed = 7u32;
    for round in 0..20_000 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let len = (seed >> 24) as usize % 40;
        let packet: Vec<u8> = (0..len).map(|i| (seed.rotate_left(i as u32 * 3) >> 8) as u8).collect();
        if let Some(frames) = parse_packet(&packet, round % 2 == 0) {
            for index in 0..frames.count {
                assert!(frames.offsets[index] + frames.sizes[index] <= packet.len());
            }
        }
        let _ = packet_duration(&packet);
    }
}
