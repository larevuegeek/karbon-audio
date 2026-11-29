use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::decoder::{AudioSpec, DecoderOptions, SampleFormat, open_audio_decoder_from};
use std::io::Cursor;

fn chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_vec();
    bytes.extend((payload.len() as i64).to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn desc(format: &[u8; 4], flags: u32, bytes_per_packet: u32, frames_per_packet: u32, channels: u32, bits: u32) -> Vec<u8> {
    let mut bytes = 48_000f64.to_be_bytes().to_vec();
    bytes.extend_from_slice(format);
    for value in [flags, bytes_per_packet, frames_per_packet, channels, bits] {
        bytes.extend(value.to_be_bytes());
    }
    chunk(b"desc", &bytes)
}

fn data(samples: &[u8]) -> Vec<u8> {
    let mut payload = 0u32.to_be_bytes().to_vec(); // compteur d'éditions
    payload.extend_from_slice(samples);
    chunk(b"data", &payload)
}

fn file(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = b"caff\0\x01\0\0".to_vec();
    bytes.extend(chunks.concat());
    bytes
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut groups = vec![(value & 0x7F) as u8];
    value >>= 7;
    while value > 0 {
        groups.push((value & 0x7F) as u8 | 0x80);
        value >>= 7;
    }
    groups.reverse();
    groups
}

/// Table pakt : pour chaque paquet, les seuls champs variables (taille et/ou durée).
fn pakt(packets: &[&[u64]], valid: i64, priming: i32, remainder: i32) -> Vec<u8> {
    let mut payload = (packets.len() as i64).to_be_bytes().to_vec();
    payload.extend(valid.to_be_bytes());
    payload.extend(priming.to_be_bytes());
    payload.extend(remainder.to_be_bytes());
    for fields in packets {
        for &value in *fields {
            payload.extend(varint(value));
        }
    }
    chunk(b"pakt", &payload)
}

fn decode(bytes: Vec<u8>) -> (AudioSpec, Vec<Vec<i32>>, Vec<Vec<f32>>) {
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    let spec = decoder.spec();
    let channels = usize::from(spec.channels);
    let (mut ints, mut floats) = (vec![Vec::new(); channels], vec![Vec::new(); channels]);
    while let Some(block) = decoder.next_block().unwrap() {
        for channel in 0..channels {
            if let Some(plane) = block.int_plane(channel) {
                ints[channel].extend_from_slice(plane);
            }
            if let Some(plane) = block.float_plane(channel) {
                floats[channel].extend_from_slice(plane);
            }
        }
    }
    (spec, ints, floats)
}

#[test]
fn detects_caf_and_maps_the_format_identifier_to_a_codec() {
    for (format, codec) in [
        (b"lpcm", AudioCodec::Pcm),
        (b"alac", AudioCodec::Alac),
        (b"aac ", AudioCodec::Aac),
        (b"flac", AudioCodec::Flac),
        (b"ec-3", AudioCodec::Eac3),
        (b".mp3", AudioCodec::Mp3),
        (b"ima4", AudioCodec::Unknown),
    ] {
        let bytes = file(&[desc(format, 0, 0, 0, 2, 16), data(&[])]);
        let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(analysis.format, AudioFormatResult::Detected(AudioFileFormat::Caf));
        assert_eq!(analysis.codec, codec, "{}", String::from_utf8_lossy(format));
    }
    assert_eq!(detect_caf_format(b"caff\0\x02\0\0"), AudioFormatResult::Unknown);
}

#[test]
fn decodes_big_and_little_endian_integers_and_floats() {
    let big = file(&[desc(b"lpcm", 0, 4, 1, 2, 16), data(&[0x80, 0x00, 0x00, 0x01])]);
    let (spec, ints, _) = decode(big);
    assert_eq!((spec.sample_rate, spec.format), (48_000, SampleFormat::Int { bits: 16 }));
    assert_eq!(ints, vec![vec![-32_768], vec![1]]);

    let little = file(&[desc(b"lpcm", FLAG_LITTLE_ENDIAN, 3, 1, 1, 24), data(&[1, 0, 0, 0xFF, 0xFF, 0x7F])]);
    assert_eq!(decode(little).1, vec![vec![1, 8_388_607]]);

    let mut samples = 0.5f32.to_le_bytes().to_vec();
    samples.extend((-1.0f32).to_le_bytes());
    let float = file(&[desc(b"lpcm", FLAG_FLOAT | FLAG_LITTLE_ENDIAN, 4, 1, 1, 32), data(&samples)]);
    let (spec, _, floats) = decode(float);
    assert_eq!(spec.format, SampleFormat::Float);
    assert_eq!(floats, vec![vec![0.5, -1.0]]);
}

#[test]
fn a_final_data_chunk_of_unknown_size_runs_to_the_end_of_the_file() {
    let mut bytes = file(&[desc(b"lpcm", 0, 2, 1, 1, 16), data(&[0, 1, 0, 2, 0, 3])]);
    let size_at = bytes.len() - 6 - 4 - 8;
    bytes[size_at..size_at + 8].copy_from_slice(&(-1i64).to_be_bytes());
    bytes.push(0); // octet isolé : pas un échantillon entier
    let layout = read_caf_layout(&mut Cursor::new(bytes.clone())).unwrap();
    assert_eq!(layout.total_frames(), 3);
    assert_eq!(decode(bytes).1, vec![vec![1, 2, 3]]);
}

#[test]
fn reads_a_packet_table_written_after_the_data() {
    // Comme FFmpeg : pakt après data. Trois paquets FLAC fictifs de tailles variables.
    let packets: [&[u64]; 3] = [&[3, 4096], &[130, 4096], &[2, 1500]];
    let bytes = file(&[
        desc(b"flac", 0, 0, 0, 2, 0),
        data(&[0; 135]),
        pakt(&packets, 9_000, 0, 692),
    ]);
    let mut cursor = Cursor::new(bytes);
    let file = read_chunks(&mut cursor, 0).unwrap();
    let (read, smpb) = read_packets(&mut cursor, &file, file.data.unwrap()).unwrap();
    assert_eq!(read, vec![(3, 4096), (130, 4096), (2, 1500)]);
    assert_eq!(smpb, Some(Mpeg4Smpb { delay: 0, padding: 692, length: 9_000 }));
}

#[test]
fn a_truncated_file_keeps_only_whole_packets() {
    let bytes = file(&[
        desc(b".mp3", 0, 0, 1152, 2, 0),
        pakt(&[&[400], &[400], &[400]], 3456, 0, 0),
        data(&[0; 900]),
    ]);
    let mut cursor = Cursor::new(bytes);
    let file = read_chunks(&mut cursor, 0).unwrap();
    let (packets, _) = read_packets(&mut cursor, &file, file.data.unwrap()).unwrap();
    assert_eq!(packets, vec![(400, 1152), (400, 1152)]);
}

#[test]
fn rebuilds_a_flac_stream_info_from_the_first_frame_header() {
    // En-tête de trame FLAC : blocs fixes 4096, 44,1 kHz, stéréo, 24 bits, trame 0, CRC-8.
    let mut frame = vec![0xFF, 0xF8, 0xC9, 0x1C, 0x00];
    let crc = frame.iter().fold(0u8, |crc, &byte| {
        (0..8).fold(crc ^ byte, |crc, _| if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 })
    });
    frame.push(crc);
    let desc = Description::parse(&desc(b"flac", 0, 0, 0, 2, 0)[12..44].try_into().unwrap());
    let info = flac_stream_info(None, &desc, &frame, &[(10, 4096), (10, 1000)], 5096).unwrap();
    let parsed = crate::source::codec::flac::parse_flac_stream_info(&info).unwrap();
    assert_eq!((parsed.sample_rate, parsed.channels, parsed.bits_per_sample), (48_000, 2, 24));
    assert_eq!((parsed.max_block_size, parsed.total_samples), (4096, 5096));
}

#[test]
fn rejects_a_missing_description_or_an_impossible_size() {
    let error = read_caf_layout(&mut Cursor::new(file(&[data(&[0; 4])]))).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let mut bad = file(&[desc(b"lpcm", 0, 2, 1, 1, 16), data(&[0; 4])]);
    bad[8 + 4..8 + 12].copy_from_slice(&(-2i64).to_be_bytes());
    assert_eq!(read_caf_layout(&mut Cursor::new(bad)).unwrap_err().kind(), io::ErrorKind::InvalidData);
}
