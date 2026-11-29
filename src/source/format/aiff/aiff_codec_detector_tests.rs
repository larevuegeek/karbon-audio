use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = id.to_vec();
    bytes.extend((payload.len() as u32).to_be_bytes());
    bytes.extend_from_slice(payload);
    if payload.len() % 2 != 0 {
        bytes.push(0);
    }
    bytes
}

fn common(bits: u16, codec: Option<&[u8; 4]>) -> Vec<u8> {
    let mut bytes = 2u16.to_be_bytes().to_vec();
    bytes.extend(0u32.to_be_bytes());
    bytes.extend(bits.to_be_bytes());
    bytes.extend([0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    if let Some(codec) = codec {
        bytes.extend(codec);
    }
    bytes
}

fn file(compressed: bool, chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut content = if compressed {
        b"AIFC".to_vec()
    } else {
        b"AIFF".to_vec()
    };
    content.extend(chunks.concat());
    chunk(b"FORM", &content)
}

#[test]
fn identifies_integer_and_float_pcm_and_keeps_other_compressions_unknown() {
    for (bits, codec, expected) in [
        (16, None, AudioCodec::Pcm),
        (24, Some(b"NONE"), AudioCodec::Pcm),
        (16, Some(b"sowt"), AudioCodec::Pcm),
        (32, Some(b"fl32"), AudioCodec::Pcm),
        (64, Some(b"fl64"), AudioCodec::Pcm),
        // G.711 identifié depuis le 27 novembre 2026 ; une compression inconnue reste Unknown.
        (8, Some(b"alaw"), AudioCodec::G711Alaw),
        (8, Some(b"ulaw"), AudioCodec::G711Mulaw),
        (16, Some(b"ima4"), AudioCodec::Unknown),
    ] {
        let bytes = file(
            codec.is_some(),
            &[chunk(b"JUNK", b"x"), chunk(b"COMM", &common(bits, codec))],
        );
        let result = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(
            result.format,
            AudioFormatResult::Detected(AudioFileFormat::Aiff)
        );
        assert_eq!(result.codec, expected);
    }
}

#[test]
fn rejects_truncation_overruns_and_invalid_common_parameters() {
    let bytes = file(false, &[chunk(b"COMM", &common(16, None))]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(&bytes[..bytes.len() - 1]))
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    for offset in [0, 6, 8] {
        let mut payload = common(16, None);
        payload[offset..offset + 2].fill(0);
        let bytes = file(false, &[chunk(b"COMM", &payload)]);
        assert_eq!(
            read_audio_analysis_from(Cursor::new(bytes))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    let bytes = file(false, &[chunk(b"COMM", &[0; 17])]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn skips_large_sample_chunks_from_nonzero_start() {
    struct Guard(Cursor<Vec<u8>>);
    impl Read for Guard {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let position = self.0.position();
            assert!(position + bytes.len() as u64 <= 57 || position >= 1000057);
            self.0.read(bytes)
        }
    }
    impl Seek for Guard {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.seek(position)
        }
    }
    let mut bytes = vec![0; 37];
    bytes.extend(file(
        false,
        &[
            chunk(b"SSND", &vec![0; 1000000]),
            chunk(b"COMM", &common(16, None)),
        ],
    ));
    let mut source = Guard(Cursor::new(bytes));
    source.0.set_position(37);
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Pcm
    );
}
