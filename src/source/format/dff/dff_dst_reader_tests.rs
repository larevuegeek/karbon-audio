use super::*;
use crate::decoder::dst::dst_test_encoder::{DstTestIndex, dst_test_file};
use std::io::Cursor;

fn layout(bytes: Vec<u8>) -> io::Result<DstLayout> {
    read_dff_dst_layout(&mut Cursor::new(bytes))
}

#[test]
fn locates_frames_frame_count_and_index() {
    let frames = vec![vec![0u8; 9], vec![0u8; 20]];
    let file = dst_test_file(2_822_400, 2, &frames, 2, true, DstTestIndex::Chunk);
    let found = layout(file.clone()).unwrap();
    assert_eq!(found.sample_rate, 2_822_400);
    assert_eq!(found.channels, 2);
    assert_eq!(found.frame_count, Some(2));
    assert_eq!(&file[found.frames_start as usize..][..4], b"FRTE");
    // FRTE (18) + DSTF 9 et bourrage (22) + DSTC (16) + DSTF 20 (32) + DSTC (16).
    assert_eq!(found.frames_end - found.frames_start, 18 + 22 + 16 + 32 + 16);
    let (start, entries) = found.index.unwrap();
    assert_eq!(entries, 2);
    assert_eq!(&file[start as usize - 12..][..4], b"DSTI");
    assert_eq!(layout(dst_test_file(2_822_400, 2, &frames, 2, false, DstTestIndex::None)).unwrap().index, None);
}

#[test]
fn rejects_uncompressed_incomplete_or_non_standard_files() {
    let file = dst_test_file(2_822_400, 2, &[vec![0; 4]], 1, false, DstTestIndex::None);
    // CMPR « DSD » : pas un flux DST.
    let mut uncompressed = file.clone();
    let position = uncompressed.windows(4).position(|window| window == b"CMPR").unwrap() + 12;
    uncompressed[position..position + 4].copy_from_slice(b"DSD ");
    assert_eq!(layout(uncompressed).unwrap_err().kind(), io::ErrorKind::InvalidData);
    // Cadence de trames autre que 75 par seconde.
    let mut rate = file.clone();
    let position = rate.windows(4).position(|window| window == b"FRTE").unwrap() + 16;
    rate[position..position + 2].copy_from_slice(&50u16.to_be_bytes());
    assert_eq!(layout(rate).unwrap_err().kind(), io::ErrorKind::Unsupported);
    // Chunk DST absent, fréquence nulle, en-tête étranger, fichier tronqué.
    let mut renamed = file.clone();
    let position = renamed.windows(4).position(|window| window == b"FRTE").unwrap() - 12;
    renamed[position..position + 4].copy_from_slice(b"JUNK");
    assert_eq!(layout(renamed).unwrap_err().kind(), io::ErrorKind::InvalidData);
    let mut silent = file.clone();
    let position = silent.windows(4).position(|window| window == b"FS  ").unwrap() + 12;
    silent[position..position + 4].copy_from_slice(&[0; 4]);
    assert_eq!(layout(silent).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(layout(b"RIFF\0\0\0\0WAVEfmt ".to_vec()).is_err());
    for cut in 0..file.len() {
        let _ = layout(file[..cut].to_vec());
    }
}
