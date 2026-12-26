use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
use std::io::Cursor;

fn header(format: u16, channels: u16, bits: u16, rate: u32, total: u32) -> Vec<u8> {
    let mut bytes = b"TTA1".to_vec();
    bytes.extend(format.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend(total.to_le_bytes());
    let crc = crate::util::crc32::crc32(&bytes);
    bytes.extend(crc.to_le_bytes());
    bytes
}

#[test]
fn computes_frame_lengths() {
    let stream = TtaStream { channels: 2, bits: 16, sample_rate: 44_100, total_samples: 100_000 };
    assert_eq!(stream.frame_length(), 46_080);
    assert_eq!(stream.frame_count(), 3);
    assert_eq!(stream.last_frame_length(), 100_000 - 2 * 46_080);
    let exact = TtaStream { total_samples: 2 * 46_080, ..stream };
    assert_eq!((exact.frame_count(), exact.last_frame_length()), (2, 46_080));
}

#[test]
fn reads_the_header_and_the_frame_table() {
    let mut bytes = header(1, 2, 24, 44_100, 50_000);
    bytes.extend([10, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0]);
    bytes.resize(bytes.len() + 30, 0);
    let header = read_tta_header(&mut Cursor::new(&bytes)).unwrap();
    assert_eq!(header.stream, TtaStream { channels: 2, bits: 24, sample_rate: 44_100, total_samples: 50_000 });
    assert_eq!(header.frames.iter().map(|frame| (frame.offset, frame.size)).collect::<Vec<_>>(), [(34, 10), (44, 20)]);

    // Table plus longue que le fichier, profondeur ou format refusés.
    assert!(read_tta_header(&mut Cursor::new(&bytes[..30])).is_err());
    assert_eq!(read_tta_header(&mut Cursor::new(header_with(1, 32))).unwrap_err().kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(read_tta_header(&mut Cursor::new(header_with(2, 16))).unwrap_err().kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(read_tta_header(&mut Cursor::new(header_with(3, 16))).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
}

fn header_with(format: u16, bits: u16) -> Vec<u8> {
    let mut bytes = header(format, 2, bits, 44_100, 10);
    bytes.extend([0; 16]);
    bytes
}

#[test]
fn detects_tta_files() {
    let bytes = header(1, 2, 16, 44_100, 1000);
    assert_eq!(detect_audio_format(&bytes[..16]), AudioFormatResult::Detected(AudioFileFormat::Tta));
    assert_eq!(detect_audio_format(&header(1, 0, 16, 44_100, 1000)[..16]), AudioFormatResult::Unknown);
    assert_eq!(detect_audio_format(&bytes[..8]), AudioFormatResult::NeedMoreData { minimum_len: 14 });
    let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
    assert_eq!((analysis.format, analysis.codec), (AudioFormatResult::Detected(AudioFileFormat::Tta), AudioCodec::Tta));
}

/// Champs abîmés (karbon-audio #1) : 28 930 canaux occupaient le décodeur une minute.
#[test]
fn rejects_impossible_channels_and_rates() {
    for (channels, rate) in [(0x7102, 44_100), (17, 44_100), (2, 2_000_000)] {
        let mut bytes = header(1, channels, 16, rate, 10);
        bytes.extend([0; 16]);
        assert_eq!(read_tta_header(&mut Cursor::new(bytes)).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    }
}
