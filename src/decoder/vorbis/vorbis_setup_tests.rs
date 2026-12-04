use super::*;
use crate::source::format::ogg::{OggPacketReader, OggReader, OggStreamEvent, read_ogg_stream_start};
use std::io::Cursor;

const STEREO: &[u8] = include_bytes!("../ogg/ogg_fixture_vorbis_stereo.ogg");
const SURROUND: &[u8] = include_bytes!("../ogg/ogg_fixture_vorbis_51.ogg");

/// Paquets d'identification et de configuration d'un fichier Ogg Vorbis.
fn headers(bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut pages = OggReader::new(Box::new(Cursor::new(bytes.to_vec()))).unwrap();
    let start = read_ogg_stream_start(&mut pages, 0).unwrap();
    let stream = &start.streams[0];
    let identification = stream.packet.clone().unwrap();
    let mut reader = OggPacketReader::new(pages, stream.serial);
    reader
        .reposition(start.data_offset, Some(stream.sequence))
        .unwrap();
    while let OggStreamEvent::Page(_) = reader.next_page().unwrap() {
        if let Some(index) =
            (0..reader.packet_count()).find(|&index| reader.packet(index).first() == Some(&5))
        {
            return (identification, reader.packet(index).to_vec());
        }
    }
    panic!("configuration absente");
}

#[test]
fn reads_identification_headers() {
    let (stereo, _) = headers(STEREO);
    assert_eq!(
        read_vorbis_identification(&stereo).unwrap(),
        VorbisIdentification {
            channels: 2,
            sample_rate: 44_100,
            short_exponent: 8,
            long_exponent: 11,
        }
    );
    let (surround, _) = headers(SURROUND);
    assert_eq!(read_vorbis_identification(&surround).unwrap().channels, 6);
    assert!(is_vorbis_identification(&stereo));
}

#[test]
fn rejects_inconsistent_identification_headers() {
    let (valid, _) = headers(STEREO);
    let mut version = valid.clone();
    version[7] = 1;
    assert_eq!(
        read_vorbis_identification(&version).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    for (offset, value) in [(11, 0), (12, 0), (28, 0x5B), (28, 0xE6), (28, 0x85), (29, 0)] {
        let mut packet = valid.clone();
        if offset == 12 {
            packet[12..16].fill(0);
        } else {
            packet[offset] = value;
        }
        assert!(
            read_vorbis_identification(&packet).is_err(),
            "octet {offset} = {value:#x}"
        );
    }
    assert!(read_vorbis_identification(&valid[..29]).is_err());
    assert!(read_vorbis_identification(b"\x03vorbis").is_err());
}

#[test]
fn reads_setup_headers() {
    for (bytes, channels) in [(STEREO, 2usize), (SURROUND, 6)] {
        let (identification, setup) = headers(bytes);
        let identification = read_vorbis_identification(&identification).unwrap();
        let setup = read_vorbis_setup(&setup, &identification).unwrap();
        assert!(!setup.codebooks.is_empty());
        assert_eq!(setup.modes.len(), 2);
        assert!(!setup.modes[0].long && setup.modes[1].long);
        for mapping in &setup.mappings {
            assert_eq!(mapping.multiplex.len(), channels);
            assert!(
                mapping
                    .couplings
                    .iter()
                    .all(|&(m, a)| m != a && usize::from(m.max(a)) < channels)
            );
        }
        assert!(
            setup
                .floors
                .iter()
                .all(|floor| matches!(floor, VorbisFloor::One(_)))
        );
    }
}

#[test]
fn truncated_or_altered_setup_headers_are_errors_not_panics() {
    let (identification, setup) = headers(STEREO);
    let identification = read_vorbis_identification(&identification).unwrap();
    for length in 0..setup.len() - 1 {
        assert!(
            read_vorbis_setup(&setup[..length], &identification).is_err(),
            "longueur {length}"
        );
    }
    let mut seed = 0x9E37_79B9u32;
    for _ in 0..2000 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let mut altered = setup.clone();
        let position = 7 + seed as usize % (altered.len() - 7);
        altered[position] ^= 1 << (seed >> 29);
        let _ = read_vorbis_setup(&altered, &identification);
    }
}
