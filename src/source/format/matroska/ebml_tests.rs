use super::*;
use std::io::Cursor;

#[test]
fn reads_ids_with_their_marker_and_sizes_without_it() {
    assert_eq!(read_id(&[0x1A, 0x45, 0xDF, 0xA3]), Some((0x1A45_DFA3, 4)));
    assert_eq!(read_id(&[0xA3]), Some((0xA3, 1)));
    assert_eq!(read_vint(&[0x81]), Some((1, 1)));
    assert_eq!(read_vint(&[0x40, 0x02]), Some((2, 2)));
    assert_eq!(read_vint(&[0x01, 0, 0, 0, 0, 0, 0x01, 0x00]), Some((256, 8)));
    assert_eq!(read_vint(&[0x00]), None);
    assert_eq!(read_vint(&[0x40]), None); // tronqué
}

#[test]
fn an_all_ones_size_is_unknown() {
    assert_eq!(read_vint(&[0xFF]), Some((UNKNOWN_SIZE, 1)));
    assert_eq!(read_vint(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), Some((UNKNOWN_SIZE, 8)));
    // Une valeur proche, mais pas entièrement à 1, reste une taille.
    assert_eq!(read_vint(&[0x7F, 0xFE]), Some((0x3FFE, 2)));
}

#[test]
fn signed_vints_of_ebml_lacing_are_offset() {
    assert_eq!(read_signed_vint(&[0xBF]), Some((0, 1))); // 63 − 63
    assert_eq!(read_signed_vint(&[0x80]), Some((-63, 1)));
    assert_eq!(read_signed_vint(&[0x5F, 0xFF]), Some((0, 2)));
    assert_eq!(read_signed_vint(&[0x60, 0x00]), Some((1, 2)));
}

#[test]
fn reads_a_header_from_a_stream_and_iterates_children() {
    let bytes = [0x1A, 0x45, 0xDF, 0xA3, 0x86, 0x42, 0x82, 0x83, b'w', b'e', b'b'];
    let mut cursor = Cursor::new(&bytes[..]);
    assert_eq!(read_header(&mut cursor).unwrap(), Some((0x1A45_DFA3, 6, 5)));
    let rest = &bytes[5..];
    let found: Vec<_> = children(rest).collect();
    assert_eq!(found, vec![(0x4282, &b"web"[..])]);
    let mut end = Cursor::new(&[][..]);
    assert_eq!(read_header(&mut end).unwrap(), None);
}

#[test]
fn decodes_numbers_and_strings() {
    assert_eq!(uint(&[0x0F, 0x42, 0x40]), 1_000_000);
    assert_eq!(int(&[0xFF, 0x38]), -200);
    assert_eq!(int(&[0x7F]), 127);
    assert_eq!(float(&48_000f32.to_be_bytes()), 48_000.0);
    assert_eq!(float(&44_100f64.to_be_bytes()), 44_100.0);
    assert_eq!(string(b"A_OPUS\0\0"), "A_OPUS");
}
