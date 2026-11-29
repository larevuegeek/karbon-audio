use super::*;
use crate::source::codec::dts::pack_dts_stream;
use std::io::Cursor;

const FIXTURE: &[u8] = include_bytes!("dts_fixture_51.dts");
const FRAME: usize = 2012;

/// Sous-flux d'extension minimal de `size` octets (en-tête court).
fn extension_substream(size: usize) -> Vec<u8> {
    let mut bytes = vec![0x64, 0x58, 0x20, 0x25];
    let word: u64 = ((size as u64 - 1) << 29) | (15 << 45);
    bytes.extend(word.to_be_bytes());
    bytes.resize(size, 0xAA);
    bytes
}

fn offsets(bytes: Vec<u8>) -> Vec<u64> {
    let length = bytes.len() as u64;
    let (mut stream, _) = DtsStream::open(Box::new(Cursor::new(bytes)), 0, length).unwrap();
    let mut offsets = Vec::new();
    while let Some(mark) = stream.next_frame(true).unwrap() {
        assert_eq!((mark.samples, mark.sample_rate), (512, 48_000));
        let index = offsets.len();
        assert_eq!(
            stream.frame_data()[..FRAME],
            FIXTURE[index * FRAME..(index + 1) * FRAME]
        );
        offsets.push(mark.offset);
    }
    offsets
}

#[test]
fn reads_odd_sized_frames_and_extension_substreams_after_alignment() {
    // Trame de taille impaire suivie directement de la suivante, puis d'un sous-flux aligné
    // sur 4 octets : le paquet comprend la trame, le bourrage et le sous-flux.
    let frames: Vec<&[u8]> = FIXTURE.chunks(FRAME).collect();
    let mut bytes = Vec::new();
    let mut expected = Vec::new();
    for frame in &frames {
        expected.push(bytes.len() as u64);
        bytes.extend_from_slice(frame);
        // Bourrage jusqu'au multiple de 4, puis un sous-flux de 64 octets.
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
        bytes.extend(extension_substream(64));
    }
    let length = bytes.len() as u64;
    let (mut stream, _) = DtsStream::open(Box::new(Cursor::new(bytes)), 0, length).unwrap();
    let mut index = 0;
    while let Some(mark) = stream.next_frame(true).unwrap() {
        assert_eq!(mark.offset, expected[index]);
        let data = stream.frame_data();
        assert_eq!(data.len(), FRAME.div_ceil(4) * 4 + 64);
        assert_eq!(data[FRAME.div_ceil(4) * 4..][..4], [0x64, 0x58, 0x20, 0x25]);
        index += 1;
    }
    assert_eq!(index, frames.len());
    assert!(!stream.is_exss_only());
}

#[test]
fn recognises_a_stream_of_lone_extension_substreams() {
    let mut bytes = vec![0xAA; 5];
    for _ in 0..4 {
        bytes.extend(extension_substream(200));
    }
    let length = bytes.len() as u64;
    let (mut stream, first) = DtsStream::open(Box::new(Cursor::new(bytes)), 0, length).unwrap();
    assert_eq!(first, 5);
    assert!(stream.is_exss_only());
    let mut count = 0;
    while let Some(mark) = stream.next_frame(true).unwrap() {
        assert_eq!(mark.offset, 5 + 200 * count);
        assert_eq!(mark.samples, 0);
        assert_eq!(stream.frame_data().len(), 200);
        count += 1;
    }
    assert_eq!(count, 4);
    assert!(stream.frame_at(205).unwrap().is_some());
    assert!(stream.frame_at(206).unwrap().is_none());
}

#[test]
fn skips_garbage_padding_and_extension_substreams_between_frames() {
    let mut bytes = vec![0x7F; 37];
    let mut expected = Vec::new();
    for (index, frame) in FIXTURE.chunks(FRAME).enumerate() {
        if index % 3 == 1 {
            bytes.extend(extension_substream(300));
        }
        if index % 4 == 2 {
            bytes.extend([0; 6]);
        }
        expected.push(bytes.len() as u64);
        bytes.extend(frame);
    }
    assert_eq!(offsets(bytes), expected);
}

#[test]
fn delivers_a_truncated_final_frame_and_reads_14_bit_containers() {
    // Dernière trame tronquée : rendue telle quelle (le décodeur en tire ce qu'il peut).
    let mut bytes = FIXTURE.to_vec();
    bytes.truncate(bytes.len() - 10);
    let length = bytes.len() as u64;
    let (mut stream, _) = DtsStream::open(Box::new(Cursor::new(bytes)), 0, length).unwrap();
    let mut sizes = Vec::new();
    while stream.next_frame(true).unwrap().is_some() {
        sizes.push(stream.frame_data().len());
    }
    assert_eq!(sizes.len(), 12);
    assert_eq!(sizes[..11], [FRAME; 11]);
    assert_eq!(sizes[11], FRAME - 10);
    let mut bytes = Vec::new();
    let mut expected = Vec::new();
    for frame in FIXTURE.chunks(FRAME) {
        expected.push(bytes.len() as u64);
        bytes.extend(pack_dts_stream(frame, DtsPacking::Be14));
    }
    let length = bytes.len() as u64;
    let (mut stream, first) = DtsStream::open(Box::new(Cursor::new(bytes)), 0, length).unwrap();
    assert_eq!(first, 0);
    let mut index = 0;
    while let Some(mark) = stream.next_frame(true).unwrap() {
        assert_eq!(mark.offset, expected[index]);
        assert_eq!(
            stream.frame_data()[..FRAME],
            FIXTURE[index * FRAME..(index + 1) * FRAME]
        );
        index += 1;
    }
    assert_eq!(index, 12);
    assert_eq!(
        stream
            .frame_at(expected[5])
            .unwrap()
            .map(|mark| mark.offset),
        Some(expected[5])
    );
    assert_eq!(stream.frame_at(expected[5] + 2).unwrap(), None);
    assert_eq!(stream.frame_at(length + 10).unwrap(), None);
}
