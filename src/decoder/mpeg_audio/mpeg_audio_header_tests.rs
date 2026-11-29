use super::*;

#[test]
fn parses_mpeg1_layer3_with_and_without_padding() {
    // FF FB : MPEG-1, layer III, sans CRC ; 90 : 128 kbit/s, 44,1 kHz ; 64 : stéréo jointe, M/S.
    let header = FrameHeader::parse(0xFFFB_9064).unwrap();
    assert_eq!(
        (
            header.version,
            header.layer,
            header.bitrate,
            header.sample_rate
        ),
        (MpegVersion::Mpeg1, 3, 128_000, 44_100)
    );
    assert_eq!(
        (header.mode, header.mode_extension),
        (ChannelMode::JointStereo, 2)
    );
    assert_eq!(
        (header.frame_len, header.samples(), header.side_info_len()),
        (417, 1152, 32)
    );
    assert!(!header.has_crc);
    assert_eq!(FrameHeader::parse(0xFFFB_9264).unwrap().frame_len, 418);
}

#[test]
fn computes_lengths_of_lower_sampling_frequencies_and_layer1() {
    // MPEG-2, layer III, 80 kbit/s, 22,05 kHz, mono : 72 × 80 000 / 22 050 = 261 octets.
    let header = FrameHeader::parse(0xFFF3_90C0).unwrap();
    assert_eq!(
        (header.version, header.sample_rate, header.frame_len),
        (MpegVersion::Mpeg2, 22_050, 261)
    );
    assert_eq!(
        (header.granules(), header.samples(), header.side_info_len()),
        (1, 576, 9)
    );
    // MPEG-2.5, 8 kHz.
    let header = FrameHeader::parse(0xFFE3_18C0).unwrap();
    assert_eq!(
        (header.version, header.sample_rate, header.sample_rate_index),
        (MpegVersion::Mpeg25, 8_000, 8)
    );
    // Couche I, CRC, 384 kbit/s, 32 kHz : (12 × 384 000 / 32 000) × 4 = 576 octets.
    let header = FrameHeader::parse(0xFFFE_C804).unwrap();
    assert_eq!(
        (
            header.layer,
            header.has_crc,
            header.header_len(),
            header.frame_len
        ),
        (1, true, 6, 576)
    );
    assert_eq!(header.samples(), 384);
}

#[test]
fn rejects_reserved_fields_forbidden_layer2_modes_and_unknown_free_format() {
    assert!(
        FrameHeader::parse(0xFFEB_9064).is_none(),
        "version réservée"
    );
    assert!(FrameHeader::parse(0xFFF9_9064).is_none(), "layer réservé");
    assert!(FrameHeader::parse(0xFFFB_F064).is_none(), "débit interdit");
    assert!(
        FrameHeader::parse(0xFFFB_9C64).is_none(),
        "fréquence réservée"
    );
    // Couche II mono à 224 kbit/s, stéréo à 32 kbit/s : combinaisons interdites.
    assert!(FrameHeader::parse(0xFFFD_B0C0).is_none());
    assert!(FrameHeader::parse(0xFFFD_1000).is_none());
    assert!(FrameHeader::parse(0xFFFD_B000).is_some());
    // Débit libre : refusé sans longueur connue, accepté avec la longueur du flux.
    assert!(FrameHeader::parse(0xFFFB_0064).is_none());
    let free = FrameHeader::parse_with(0xFFFB_0264, Some(1000)).unwrap();
    assert_eq!((free.frame_len, free.bitrate), (1001, 306_556));
}

#[test]
fn compares_stream_parameters() {
    let first = FrameHeader::parse(0xFFFB_9064).unwrap();
    assert!(
        first.is_similar(&FrameHeader::parse(0xFFFB_B260).unwrap()),
        "débit variable"
    );
    assert!(
        !first.is_similar(&FrameHeader::parse(0xFFFB_90C4).unwrap()),
        "mono"
    );
    assert!(
        !first.is_similar(&FrameHeader::parse(0xFFFB_9464).unwrap()),
        "48 kHz"
    );
}
