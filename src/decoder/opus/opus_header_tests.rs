use super::*;

fn head(channels: u8, family: u8, table: &[u8]) -> Vec<u8> {
    let mut packet = b"OpusHead".to_vec();
    packet.extend([1, channels]);
    packet.extend(312u16.to_le_bytes());
    packet.extend(44_100u32.to_le_bytes());
    packet.extend((-256i16).to_le_bytes());
    packet.push(family);
    packet.extend(table);
    packet
}

#[test]
fn parses_family_zero_and_one() {
    let header = OpusHeader::parse_ogg(&head(2, 0, &[])).unwrap();
    assert_eq!(
        (header.channels, header.pre_skip, header.input_rate, header.output_gain, header.streams, header.coupled),
        (2, 312, 44_100, -256, 1, 1)
    );
    assert_eq!(header.mapping, [0, 1]);
    assert_eq!(header.output_order(), [0, 1]);
    // 5.1 : 4 flux dont 2 couplés, ordre Vorbis rendu en ordre WAVE.
    let header = OpusHeader::parse_ogg(&head(6, 1, &[4, 2, 0, 4, 1, 2, 3, 5])).unwrap();
    assert_eq!((header.streams, header.coupled), (4, 2));
    assert_eq!(header.output_order(), [0, 2, 1, 5, 3, 4]);
    // Canal muet (255) accepté.
    assert!(OpusHeader::parse_ogg(&head(3, 1, &[2, 1, 0, 255, 2])).is_ok());
}

#[test]
fn rejects_inconsistent_descriptions() {
    assert!(OpusHeader::parse_ogg(b"OpusHead").is_err());
    assert!(OpusHeader::parse_ogg(&head(0, 0, &[])).is_err());
    assert!(OpusHeader::parse_ogg(&head(3, 0, &[])).is_err());
    assert!(OpusHeader::parse_ogg(&head(2, 1, &[1, 1, 0])).is_err());
    assert!(OpusHeader::parse_ogg(&head(2, 1, &[1, 2, 0, 1])).is_err());
    assert!(OpusHeader::parse_ogg(&head(2, 1, &[1, 1, 0, 3])).is_err());
    assert!(OpusHeader::parse_ogg(&head(9, 1, &[9, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8])).is_err());
    let mut future = head(2, 0, &[]);
    future[8] = 0x10;
    assert_eq!(OpusHeader::parse_ogg(&future).unwrap_err().kind(), std::io::ErrorKind::Unsupported);
}

#[test]
fn parses_the_mpeg4_dops_box() {
    let mut dops = vec![0, 2];
    dops.extend(312u16.to_be_bytes());
    dops.extend(48_000u32.to_be_bytes());
    dops.extend(512i16.to_be_bytes());
    dops.push(0);
    let header = OpusHeader::parse_dops(&dops).unwrap();
    assert_eq!((header.channels, header.pre_skip, header.input_rate, header.output_gain), (2, 312, 48_000, 512));
    assert!(OpusHeader::parse_dops(&dops[..10]).is_err());
}
