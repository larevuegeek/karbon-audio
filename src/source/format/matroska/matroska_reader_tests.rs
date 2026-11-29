use super::*;
use crate::source::format::matroska::matroska_test_file::{
    audio_track, cluster, element, file, open_element, simple_block, uint as element_uint, xiph_laced_block,
};
use std::io::Cursor;

fn pcm_track(extra: &[Vec<u8>]) -> Vec<u8> {
    audio_track("A_PCM/INT/LIT", &[], 48_000.0, 1, 16, extra)
}

fn packets(bytes: Vec<u8>) -> Vec<(Option<i64>, Vec<u8>, i64)> {
    let mut reader = MatroskaReader::open(Box::new(Cursor::new(bytes))).unwrap();
    let mut found = Vec::new();
    while let Some(packet) = reader.next_packet().unwrap() {
        found.push((packet.time, packet.data.to_vec(), packet.discard_padding));
    }
    found
}

#[test]
fn reads_blocks_across_clusters_with_absolute_times() {
    let bytes = file(
        "matroska",
        &[pcm_track(&[])],
        None,
        &[cluster(0, &[simple_block(0, &[1, 2]), simple_block(20, &[3, 4])]), cluster(1000, &[simple_block(5, &[5, 6])])],
    );
    let found = packets(bytes);
    assert_eq!(
        found,
        vec![(Some(0), vec![1, 2], 0), (Some(20), vec![3, 4], 0), (Some(1005), vec![5, 6], 0)]
    );
}

#[test]
fn splits_xiph_lacing_and_dates_only_the_first_frame() {
    let long = vec![9; 300];
    let bytes = file("webm", &[pcm_track(&[])], None, &[cluster(10, &[xiph_laced_block(0, &[&[1], &long, &[2, 3]])])]);
    let found = packets(bytes);
    assert_eq!(found.len(), 3);
    assert_eq!((found[0].0, found[0].1.clone()), (Some(10), vec![1]));
    assert_eq!((found[1].0, found[1].1.len()), (None, 300));
    assert_eq!((found[2].0, found[2].1.clone()), (None, vec![2, 3]));
}

#[test]
fn ebml_and_fixed_lacing_split_frames() {
    let mut frames = Vec::new();
    // EBML : 3 trames de 2, 5 et 1 octets ; première taille 2, puis écart +3.
    let mut block = vec![0x81, 0, 0, 0x80 | (3 << 1), 2, 0x82, 0xBF + 3];
    block.extend([1, 1, 2, 2, 2, 2, 2, 3]);
    split_lacing(&block, 4, 3, &mut frames).unwrap();
    assert_eq!(frames, vec![(7, 9), (9, 14), (14, 15)]);
    frames.clear();
    // Fixe : 2 trames de 3 octets.
    let block = [0x81, 0, 0, 0x80 | (2 << 1), 1, 7, 7, 7, 8, 8, 8];
    split_lacing(&block, 4, 2, &mut frames).unwrap();
    assert_eq!(frames, vec![(5, 8), (8, 11)]);
    frames.clear();
    // 5 octets ne se répartissent pas en 2 trames égales.
    assert!(split_lacing(&block[..10], 4, 2, &mut frames).is_err());
}

#[test]
fn restores_stripped_headers_and_reads_discard_padding() {
    // Retrait d'en-tête : chaque trame commence par 0B 77, retiré du fichier.
    let compression = element(0x5034, &[element_uint(0x4254, 3), element(0x4255, &[0x0B, 0x77])].concat());
    let encodings = element(0x6D80, &element(0x6240, &compression));
    let group = element(0xA0, &[element(0xA1, &[0x81, 0, 5, 0, 0xAA]), element_uint(0x75A2, 2_500_000)].concat());
    let bytes = file("matroska", &[pcm_track(&[encodings])], None, &[cluster(0, &[simple_block(0, &[0x11]), group])]);
    let found = packets(bytes);
    assert_eq!(found, vec![(Some(0), vec![0x0B, 0x77, 0x11], 0), (Some(5), vec![0x0B, 0x77, 0xAA], 2_500_000)]);
}

#[test]
fn an_unknown_size_cluster_ends_at_the_next_cluster() {
    let mut open = open_element(0x1F43_B675);
    open.extend(element_uint(0xE7, 0));
    open.extend(simple_block(0, &[1]));
    let bytes = file("matroska", &[pcm_track(&[])], None, &[open, cluster(500, &[simple_block(1, &[2])])]);
    let times: Vec<_> = packets(bytes).into_iter().map(|(time, ..)| time).collect();
    assert_eq!(times, vec![Some(0), Some(501)]);
}

#[test]
fn seeks_through_a_cluster_index_without_cues() {
    let clusters: Vec<_> = (0..5).map(|index| cluster(index * 1000, &[simple_block(0, &[index as u8])])).collect();
    let bytes = file("matroska", &[pcm_track(&[])], None, &clusters);
    let mut reader = MatroskaReader::open(Box::new(Cursor::new(bytes))).unwrap();
    reader.seek_to_time(2_500).unwrap();
    let packet = reader.next_packet().unwrap().unwrap();
    assert_eq!((packet.time, packet.data), (Some(2000), &[2][..]));
    reader.seek_to_time(-5).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, &[0]);
    reader.seek_to_time(99_999).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, &[4]);
}

#[test]
fn seeks_through_cues_relative_to_the_segment() {
    let clusters: Vec<_> = (0..3).map(|index| cluster(index * 1000, &[simple_block(0, &[index as u8])])).collect();
    // Les positions des Cues dépendent de la taille des Cues : on les calcule en deux temps.
    let cue = |time: u64, position: u64| {
        let positions = element(0xB7, &[element_uint(0xF7, 1), element_uint(0xF1, position)].concat());
        element(0xBB, &[element_uint(0xB3, time), positions].concat())
    };
    let draft = element(0x1C53_BB6B, &[cue(0, 0), cue(1000, 0), cue(2000, 0)].concat());
    let info = element(0x1549_A966, &element_uint(0x2A_D7B1, 1_000_000));
    let tracks = element(0x1654_AE6B, &pcm_track(&[]));
    let first = (info.len() + tracks.len() + draft.len()) as u64;
    let offsets: Vec<u64> = clusters.iter().scan(first, |at, cluster| {
        let here = *at;
        *at += cluster.len() as u64;
        Some(here)
    }).collect();
    let cues = element(0x1C53_BB6B, &[cue(0, offsets[0]), cue(1000, offsets[1]), cue(2000, offsets[2])].concat());
    let bytes = file("matroska", &[pcm_track(&[])], Some(cues), &clusters);
    let mut reader = MatroskaReader::open(Box::new(Cursor::new(bytes))).unwrap();
    assert_eq!(reader.segment().cues.len(), 3);
    reader.seek_to_time(1_999).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, &[1]);
}

#[test]
fn rejects_another_ebml_document_type() {
    let bytes = file("notmatroska", &[pcm_track(&[])], None, &[]);
    let error = MatroskaReader::open(Box::new(Cursor::new(bytes))).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}
