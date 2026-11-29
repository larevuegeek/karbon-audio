use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn page(packet: &[u8], flags: u8) -> Vec<u8> {
    let mut bytes = b"OggS".to_vec();
    bytes.extend([0, flags]);
    bytes.extend([0; 20]);
    let mut lacing = vec![255; packet.len() / 255];
    lacing.push((packet.len() % 255) as u8);
    bytes.push(lacing.len() as u8);
    bytes.extend(lacing);
    bytes.extend_from_slice(packet);
    bytes
}

fn opus() -> Vec<u8> {
    let mut packet = b"OpusHead".to_vec();
    packet.extend([1, 2, 0, 0]);
    packet.extend(48000u32.to_le_bytes());
    packet.extend([0; 3]);
    packet
}

#[test]
fn identifies_opus_vorbis_and_ogg_flac_from_bos_packets() {
    let mut vorbis = vec![0; 30];
    vorbis[..7].copy_from_slice(b"\x01vorbis");
    vorbis[11] = 2;
    vorbis[12..16].copy_from_slice(&48000u32.to_le_bytes());
    vorbis[28] = 0xB8;
    vorbis[29] = 1;
    let mut flac = b"\x7FFLAC\x01\x00\x00\x00fLaC\x00\x00\x00\x22".to_vec();
    flac.extend([0; 34]);
    for (packet, codec) in [
        (opus(), AudioCodec::Opus),
        (vorbis, AudioCodec::Vorbis),
        (flac, AudioCodec::Flac),
    ] {
        let result = read_audio_analysis_from(Cursor::new(page(&packet, 2))).unwrap();
        assert_eq!(
            result.format,
            AudioFormatResult::Detected(AudioFileFormat::Ogg)
        );
        assert_eq!(result.codec, codec);
    }
}

#[test]
fn skips_other_bos_streams_and_stops_before_data_pages() {
    let mut bytes = page(b"unknown", 2);
    bytes.extend(page(&opus(), 2));
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Opus
    );
    let mut bytes = page(b"unknown", 2);
    bytes.extend(page(&opus(), 0)); // Une signature dans les données n'est pas un en-tête BOS.
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Unknown
    );
}

#[test]
fn rejects_truncated_and_inconsistent_descriptions() {
    let mut truncated = page(&opus(), 2);
    truncated.pop();
    assert_eq!(
        read_audio_analysis_from(Cursor::new(truncated))
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    let mut packet = opus();
    packet[9] = 0;
    assert_eq!(
        read_audio_analysis_from(Cursor::new(page(&packet, 2)))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    packet[9] = 2;
    packet[8] = 16;
    assert_eq!(
        read_audio_analysis_from(Cursor::new(page(&packet, 2)))
            .unwrap()
            .codec,
        AudioCodec::Unknown
    );
}

#[test]
fn limits_reads_and_does_not_load_long_unknown_packets() {
    struct Guard {
        cursor: Cursor<Vec<u8>>,
        read: usize,
        forbidden: std::ops::Range<u64>,
    }
    impl Read for Guard {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let position = self.cursor.position();
            assert!(
                position + buffer.len() as u64 <= self.forbidden.start
                    || position >= self.forbidden.end
            );
            let count = self.cursor.read(buffer)?;
            self.read += count;
            Ok(count)
        }
    }
    impl Seek for Guard {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.cursor.seek(position)
        }
    }
    let first = page(&vec![0; 60000], 2);
    let content = 27 + 60000 / 255 + 1;
    let mut bytes = vec![0; 37];
    bytes.extend(&first);
    bytes.extend(page(&opus(), 2));
    let mut source = Guard {
        cursor: Cursor::new(bytes),
        read: 0,
        forbidden: (37 + content + 512) as u64..(37 + first.len()) as u64,
    };
    source.cursor.set_position(37);
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Opus
    );
    let bytes = page(&vec![0; 512], 2).repeat(256);
    let mut source = Guard {
        cursor: Cursor::new(bytes),
        read: 0,
        forbidden: u64::MAX..u64::MAX,
    };
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Unknown
    );
    assert!(source.read <= 16 + 64 * 1024);
}
