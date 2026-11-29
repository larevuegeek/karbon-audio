use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn file() -> Vec<u8> {
    let mut bytes = vec![0; 92 + 8192];
    bytes[..4].copy_from_slice(b"DSD ");
    bytes[4..12].copy_from_slice(&28u64.to_le_bytes());
    let size = bytes.len() as u64;
    bytes[12..20].copy_from_slice(&size.to_le_bytes());
    bytes[28..32].copy_from_slice(b"fmt ");
    bytes[32..40].copy_from_slice(&52u64.to_le_bytes());
    for (offset, value) in [
        (40, 1u32),
        (48, 2),
        (52, 2),
        (56, 2_822_400),
        (60, 1),
        (72, 4096),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[64..72].copy_from_slice(&32768u64.to_le_bytes());
    bytes[80..84].copy_from_slice(b"data");
    bytes[84..92].copy_from_slice(&8204u64.to_le_bytes());
    bytes
}

#[test]
fn identifies_dsd_for_both_bit_orders_and_higher_rates() {
    for order in [1u32, 8] {
        let mut bytes = file();
        bytes[60..64].copy_from_slice(&order.to_le_bytes());
        bytes[56..60].copy_from_slice(&11_289_600u32.to_le_bytes());
        let result = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(
            result.format,
            AudioFormatResult::Detected(AudioFileFormat::Dsf)
        );
        assert_eq!(result.codec, AudioCodec::Dsd);
    }
}

#[test]
fn future_version_or_format_keeps_unknown_codec() {
    for offset in [40, 44] {
        let mut bytes = file();
        bytes[offset..offset + 4].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
            AudioCodec::Unknown
        );
    }
}

#[test]
fn rejects_truncated_descriptions_declared_sizes_and_invalid_fields() {
    let valid = file();
    for length in [12, 15, 16, 79, 92] {
        let error = read_audio_analysis_from(Cursor::new(&valid[..length])).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
    for (offset, value) in [(48, 8u32), (52, 6), (56, 0), (60, 16), (72, 0), (76, 1)] {
        let mut bytes = file();
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert_eq!(
            read_audio_analysis_from(Cursor::new(bytes))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    for (offset, size) in [(12, 79u64), (32, 51), (32, u64::MAX)] {
        let mut bytes = file();
        bytes[offset..offset + 8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(
            read_audio_analysis_from(Cursor::new(bytes))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

struct DescriptionOnly {
    cursor: Cursor<Vec<u8>>,
    read: usize,
    start: u64,
}

impl Read for DescriptionOnly {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        assert!(
            self.cursor.position() + buffer.len() as u64 <= self.start + 80,
            "lecture au-delà de fmt"
        );
        let length = self.cursor.read(buffer)?;
        self.read += length;
        Ok(length)
    }
}

impl Seek for DescriptionOnly {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

#[test]
fn reuses_prefix_and_reads_only_80_bytes_from_a_nonzero_start() {
    let mut bytes = vec![0; 37];
    bytes.extend(file());
    let mut source = DescriptionOnly {
        cursor: Cursor::new(bytes),
        read: 0,
        start: 37,
    };
    source.seek(SeekFrom::Start(37)).unwrap();
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Dsd
    );
    assert_eq!(source.read, 80);
}
