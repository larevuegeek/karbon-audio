use super::*;

// STREAMINFO d'un 44,1 kHz stéréo 16 bits, 4096 échantillons par bloc,
// 10 000 000 échantillons par canal. Construit champ par champ pour rester lisible.
fn sample(sample_rate: u32, channels: u8, bits: u8, total: u64) -> [u8; 34] {
    let mut bytes = [0u8; 34];
    bytes[0..2].copy_from_slice(&4096u16.to_be_bytes());
    bytes[2..4].copy_from_slice(&4096u16.to_be_bytes());
    bytes[4..7].copy_from_slice(&[0x00, 0x00, 0x0E]);
    bytes[7..10].copy_from_slice(&[0x00, 0x34, 0x12]);
    let packed = (u64::from(sample_rate) << 44)
        | (u64::from(channels - 1) << 41)
        | (u64::from(bits - 1) << 36)
        | total;
    bytes[10..18].copy_from_slice(&packed.to_be_bytes());
    bytes[18..34].copy_from_slice(&[0xAB; 16]);
    bytes
}

#[test]
fn reads_every_field_including_the_packed_ones() {
    let info = parse_flac_stream_info(&sample(44_100, 2, 16, 10_000_000)).unwrap();
    assert_eq!(
        info,
        FlacStreamInfo {
            min_block_size: 4096,
            max_block_size: 4096,
            min_frame_size: 14,
            max_frame_size: 0x3412,
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 16,
            total_samples: 10_000_000,
            md5: [0xAB; 16],
        }
    );
    assert!(info.has_md5());
}

#[test]
fn reads_the_extremes_of_the_packed_fields() {
    // 20 bits de fréquence, 8 canaux, 32 bits, 36 bits d'échantillons : tous les bits à 1.
    let info = parse_flac_stream_info(&sample(0xF_FFFF, 8, 32, 0xF_FFFF_FFFF)).unwrap();
    assert_eq!(info.sample_rate, 1_048_575);
    assert_eq!(info.channels, 8);
    assert_eq!(info.bits_per_sample, 32);
    assert_eq!(info.total_samples, 0xF_FFFF_FFFF);

    // Hi-res courant : 192 kHz, 24 bits, 6 canaux.
    let info = parse_flac_stream_info(&sample(192_000, 6, 24, 1)).unwrap();
    assert_eq!((info.sample_rate, info.channels, info.bits_per_sample), (192_000, 6, 24));
}

#[test]
fn unknown_sizes_total_and_md5_are_allowed() {
    let mut bytes = sample(48_000, 1, 24, 0);
    bytes[4..10].fill(0);
    bytes[18..34].fill(0);
    let info = parse_flac_stream_info(&bytes).unwrap();
    assert_eq!((info.min_frame_size, info.max_frame_size, info.total_samples), (0, 0, 0));
    assert!(!info.has_md5());
}

#[test]
fn rejects_truncated_content() {
    let bytes = sample(44_100, 2, 16, 1);
    let error = parse_flac_stream_info(&bytes[..33]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn tolerates_block_sizes_that_frames_will_correct() {
    // Fixtures « faulty » du testbench FLAC : blocs de 1 et de 65 536 (écrit 0).
    for (min, max) in [(1u16, 1u16), (0, 0), (8192, 4096)] {
        let mut bytes = sample(44_100, 2, 16, 1);
        bytes[0..2].copy_from_slice(&min.to_be_bytes());
        bytes[2..4].copy_from_slice(&max.to_be_bytes());
        assert_eq!(parse_flac_stream_info(&bytes).unwrap().max_block_size, max);
    }
}

#[test]
fn rejects_values_that_prevent_decoding() {
    let mut cases = Vec::new();

    let mut inverted_frames = sample(44_100, 2, 16, 1);
    inverted_frames[4..7].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    cases.push(inverted_frames);

    cases.push(sample(0, 2, 16, 1));
    cases.push(sample(44_100, 2, 3, 1));

    for bytes in cases {
        let error = parse_flac_stream_info(&bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
