use super::*;
use crate::source::format::ogg::ogg_crc::ogg_crc32;
use crate::source::format::ogg::ogg_page::OGG_NO_GRANULE;
use crate::source::format::ogg::{
    OggPacketReader, OggStreamEvent, read_ogg_last_granule, read_ogg_stream_start,
};
use std::io::Cursor;

/// CRC octet par octet, sans table : référence des tables « slicing-by-4 ».
fn crc_reference(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in bytes {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Page Ogg valide : `segments` donne la table de laçage, `body` le contenu.
pub(super) fn page(
    flags: u8,
    granule: u64,
    serial: u32,
    sequence: u32,
    lacing: &[u8],
    body: &[u8],
) -> Vec<u8> {
    let mut bytes = b"OggS".to_vec();
    bytes.extend([0, flags]);
    bytes.extend(granule.to_le_bytes());
    bytes.extend(serial.to_le_bytes());
    bytes.extend(sequence.to_le_bytes());
    bytes.extend([0; 4]);
    bytes.push(lacing.len() as u8);
    bytes.extend_from_slice(lacing);
    bytes.extend_from_slice(body);
    let crc = ogg_crc32(&bytes);
    bytes[22..26].copy_from_slice(&crc.to_le_bytes());
    bytes
}

/// Laçage d'un paquet complet de `length` octets.
fn lacing_of(length: usize) -> Vec<u8> {
    let mut lacing = vec![255; length / 255];
    lacing.push((length % 255) as u8);
    lacing
}

fn reader(bytes: Vec<u8>) -> OggReader {
    OggReader::new(Box::new(Cursor::new(bytes))).unwrap()
}

#[test]
fn crc_tables_match_bitwise_reference() {
    let data: Vec<u8> = (0..1031u32).map(|value| (value * 7 + value / 3) as u8).collect();
    for length in [0, 1, 3, 4, 5, 17, 1031] {
        assert_eq!(ogg_crc32(&data[..length]), crc_reference(&data[..length]));
    }
}

#[test]
fn reads_pages_and_resynchronizes_after_garbage_and_bad_crc() {
    let first = page(2, 0, 7, 0, &[3], b"abc");
    let mut corrupt = page(0, 10, 7, 1, &[2], b"de");
    corrupt[29] ^= 1;
    let last = page(4, 20, 7, 2, &[1], b"f");
    let mut bytes = b"xxOgg".to_vec();
    bytes.extend(&first);
    bytes.extend(&corrupt);
    bytes.extend(b"OggSjunk");
    bytes.extend(&last);
    let mut pages = reader(bytes);
    let found = pages.next_page().unwrap().unwrap();
    assert_eq!(
        (found.offset, found.header.first, found.header.serial),
        (5, true, 7)
    );
    assert_eq!(found.header.body(pages.page_bytes()), b"abc");
    let found = pages.next_page().unwrap().unwrap();
    assert_eq!((found.header.granule, found.header.last), (20, true));
    assert!(pages.next_page().unwrap().is_none());
}

#[test]
fn truncated_final_page_ends_cleanly() {
    let mut bytes = page(2, 0, 1, 0, &[3], b"abc");
    let second = page(0, 5, 1, 1, &[100], &[9; 100]);
    bytes.extend(&second[..60]);
    let mut pages = reader(bytes);
    assert!(pages.next_page().unwrap().is_some());
    assert!(pages.next_page().unwrap().is_none());
}

#[test]
fn assembles_packets_across_pages_and_drops_orphan_continuations() {
    let packet: Vec<u8> = (0..600u32).map(|value| value as u8).collect();
    let mut bytes = page(2, 0, 9, 0, &[1], b"h");
    let data_offset = bytes.len() as u64;
    // Paquet de 600 octets réparti sur deux pages, suivi d'un paquet court.
    bytes.extend(page(0, OGG_NO_GRANULE, 9, 1, &[255, 255], &packet[..510]));
    let mut lacing = vec![90];
    lacing.push(2);
    let mut body = packet[510..].to_vec();
    body.extend(b"zz");
    bytes.extend(page(1, 100, 9, 2, &lacing, &body));
    // Page d'un autre flux, ignorée.
    bytes.extend(page(0, 1, 3, 1, &[1], b"o"));
    // Page manquante (séquence 4) : la continuation de la page 5 est abandonnée.
    bytes.extend(page(1, 200, 9, 5, &[4, 1], b"lostk"));
    let mut packets = OggPacketReader::new(reader(bytes), 9);
    packets.reposition(0, None).unwrap();
    assert!(matches!(packets.next_page().unwrap(), OggStreamEvent::Chained { .. }));
    packets.reposition(data_offset, Some(0)).unwrap();
    let OggStreamEvent::Page(first) = packets.next_page().unwrap() else {
        panic!()
    };
    assert_eq!(
        (first.header.granule, packets.packet_count()),
        (OGG_NO_GRANULE, 0)
    );
    let OggStreamEvent::Page(second) = packets.next_page().unwrap() else {
        panic!()
    };
    assert_eq!(second.header.granule, 100);
    assert_eq!(packets.packet_count(), 2);
    assert_eq!(packets.packet(0), &packet[..]);
    assert_eq!(packets.packet(1), b"zz");
    let OggStreamEvent::Page(_) = packets.next_page().unwrap() else {
        panic!()
    };
    assert_eq!(packets.packet_count(), 1);
    assert_eq!(packets.packet(0), b"k");
    assert_eq!(packets.next_page().unwrap(), OggStreamEvent::End);
}

#[test]
fn finds_bos_streams_and_last_granule() {
    let mut bytes = page(2, 0, 5, 0, &lacing_of(4), b"abcd");
    bytes.extend(page(2, 0, 2, 0, &[255], &[1; 255]));
    let data_offset = bytes.len() as u64;
    for sequence in 1..40u32 {
        bytes.extend(page(
            0,
            u64::from(sequence) * 1000,
            5,
            sequence,
            &lacing_of(3000),
            &[0; 3000],
        ));
    }
    bytes.extend(page(4, 39_500, 5, 40, &[10], &[0; 10]));
    bytes.extend(page(0, 7, 2, 1, &[1], &[0]));
    let mut pages = reader(bytes);
    let start = read_ogg_stream_start(&mut pages, 0).unwrap();
    assert_eq!(start.data_offset, data_offset);
    assert_eq!(start.streams.len(), 2);
    assert_eq!(start.streams[0].packet.as_deref(), Some(&b"abcd"[..]));
    assert_eq!(start.streams[1].packet, None);
    assert_eq!(
        read_ogg_last_granule(&mut pages, 5, data_offset).unwrap(),
        Some(39_500)
    );
    assert_eq!(
        read_ogg_last_granule(&mut pages, 2, data_offset).unwrap(),
        Some(7)
    );
    assert_eq!(read_ogg_last_granule(&mut pages, 99, data_offset).unwrap(), None);
}

#[test]
#[ignore = "mesure de vitesse manuelle"]
fn crc_speed() {
    let data: Vec<u8> = (0..64u32 << 20).map(|value| (value * 31 >> 3) as u8).collect();
    let mut best = std::time::Duration::MAX;
    let mut crc = 0;
    for _ in 0..5 {
        let started = std::time::Instant::now();
        crc ^= ogg_crc32(&data);
        best = best.min(started.elapsed());
    }
    println!("CRC Ogg : {:.0} Mo/s ({crc})", 64.0 / best.as_secs_f64());
}
