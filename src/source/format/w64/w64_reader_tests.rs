use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::decoder::{DecoderOptions, open_audio_decoder_from};
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn chunk(guid: [u8; 16], payload: &[u8]) -> Vec<u8> {
    let mut bytes = guid.to_vec();
    bytes.extend((payload.len() as u64 + CHUNK_HEADER_LEN).to_le_bytes());
    bytes.extend_from_slice(payload);
    // Alignement sur 8 octets, hors taille déclarée.
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    bytes
}

fn fmt(tag: u16, channels: u16, bits: u16) -> Vec<u8> {
    let align = channels * (bits / 8);
    let mut bytes = tag.to_le_bytes().to_vec();
    bytes.extend(channels.to_le_bytes());
    bytes.extend(44_100u32.to_le_bytes());
    bytes.extend((44_100 * u32::from(align)).to_le_bytes());
    bytes.extend(align.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    bytes
}

fn file(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body = chunks.concat();
    let mut bytes = RIFF_GUID.to_vec();
    bytes.extend((HEADER_LEN + body.len() as u64).to_le_bytes());
    bytes.extend(WAVE_GUID);
    bytes.extend(body);
    bytes
}

fn decode(bytes: Vec<u8>) -> (crate::decoder::AudioSpec, Vec<Vec<i32>>) {
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    let spec = decoder.spec();
    let mut planes = vec![Vec::new(); usize::from(spec.channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    (spec, planes)
}

#[test]
fn detects_wave64_and_reads_the_fmt_codec() {
    let bytes = file(&[chunk(FMT_GUID, &fmt(1, 2, 16)), chunk(DATA_GUID, &[0; 8])]);
    let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
    assert_eq!(analysis.format, AudioFormatResult::Detected(AudioFileFormat::W64));
    assert_eq!(analysis.codec, AudioCodec::Pcm);

    let alaw = file(&[chunk(FMT_GUID, &fmt(6, 1, 8)), chunk(DATA_GUID, &[0; 4])]);
    assert_eq!(read_audio_analysis_from(Cursor::new(alaw)).unwrap().codec, AudioCodec::G711Alaw);
}

#[test]
fn a_plain_riff_or_a_lookalike_guid_is_not_wave64() {
    let mut lookalike = file(&[chunk(FMT_GUID, &fmt(1, 2, 16))]);
    lookalike[15] = 1;
    let analysis = read_audio_analysis_from(Cursor::new(lookalike)).unwrap();
    assert_ne!(analysis.format, AudioFormatResult::Detected(AudioFileFormat::W64));
}

#[test]
fn decodes_24_bit_samples_after_skipping_unknown_and_odd_sized_chunks() {
    // Deux trames stéréo 24 bits : (1, -1), (8 388 607, -8 388 608).
    let data = [1, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0, 0, 0x80];
    let mut junk_guid = FMT_GUID;
    junk_guid[..4].copy_from_slice(b"junk");
    let bytes = file(&[
        chunk(junk_guid, &[1, 2, 3]),
        chunk(FMT_GUID, &fmt(1, 2, 24)),
        chunk(DATA_GUID, &data),
    ]);
    let (spec, planes) = decode(bytes);
    assert_eq!((spec.sample_rate, spec.channels), (44_100, 2));
    assert_eq!(planes, vec![vec![1, 8_388_607], vec![-1, -8_388_608]]);
}

#[test]
fn a_truncated_data_chunk_stops_at_the_last_whole_frame() {
    let mut bytes = file(&[chunk(FMT_GUID, &fmt(1, 2, 16)), chunk(DATA_GUID, &[1, 0, 2, 0, 3, 0, 4, 0])]);
    // Enregistrement interrompu : trois octets perdus, tailles déclarées inchangées.
    bytes.truncate(bytes.len() - 3);
    let mut cursor = Cursor::new(bytes);
    let layout = read_w64_layout(&mut cursor).unwrap();
    assert_eq!(layout.total_frames(), 1);
    let (_, planes) = decode(cursor.into_inner());
    assert_eq!(planes, vec![vec![1], vec![2]]);
}

#[test]
fn rejects_an_impossible_chunk_size() {
    let mut data = chunk(DATA_GUID, &[0; 8]);
    data[16..24].copy_from_slice(&4u64.to_le_bytes());
    let bytes = file(&[chunk(FMT_GUID, &fmt(1, 2, 16)), data]);
    let error = read_w64_layout(&mut Cursor::new(bytes)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}
