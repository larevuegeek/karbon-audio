use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = id.to_vec();
    bytes.extend((payload.len() as u64).to_be_bytes());
    bytes.extend_from_slice(payload);
    if payload.len() & 1 != 0 {
        bytes.push(0);
    }
    bytes
}

fn file(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut content = b"DSD ".to_vec();
    content.extend(chunks.concat());
    chunk(b"FRM8", &content)
}

fn property(codec: &[u8; 4]) -> Vec<u8> {
    let mut compression = codec.to_vec();
    compression.extend_from_slice(b"\x03DSD");
    let mut payload = b"SND ".to_vec();
    payload.extend(chunk(b"CMPR", &compression));
    chunk(b"PROP", &payload)
}

#[test]
fn identifies_dsd_and_dst_in_sound_properties() {
    for (id, codec) in [
        (b"DSD ", AudioCodec::Dsd),
        (b"DST ", AudioCodec::Dst),
        (b"XXXX", AudioCodec::Unknown),
    ] {
        let bytes = file(&[chunk(b"FVER", &0x01050000u32.to_be_bytes()), property(id)]);
        let result = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(
            result.format,
            AudioFormatResult::Detected(AudioFileFormat::Dff)
        );
        assert_eq!(result.codec, codec);
    }
}

#[test]
fn respects_property_scope_and_odd_padding() {
    let wrong_property = chunk(b"PROP", b"XXXXCMPR\0\0\0\0\0\0\0\x05DSD \0\0");
    let bytes = file(&[chunk(b"JUNK", b"x"), wrong_property, property(b"DST ")]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Dst
    );
    let bytes = file(&[chunk(b"CMPR", b"DSD \0"), chunk(b"DSD ", &[0; 20])]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Unknown
    );
}

#[test]
fn rejects_physical_and_parent_overruns_and_invalid_compression_names() {
    let valid = file(&[property(b"DSD ")]);
    let mut truncated = valid.clone();
    truncated.pop();
    assert_eq!(
        read_audio_analysis_from(Cursor::new(truncated))
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    let mut overflow = valid.clone();
    overflow[4..12].copy_from_slice(&u64::MAX.to_be_bytes());
    assert_eq!(
        read_audio_analysis_from(Cursor::new(overflow))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    for position in [20, 36] {
        // Taille de PROP, puis de CMPR.
        let mut bytes = valid.clone();
        bytes[position..position + 8].copy_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(
            read_audio_analysis_from(Cursor::new(bytes))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    let mut bad_name = valid;
    bad_name[48] = 255;
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bad_name))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let bytes = file(&[chunk(b"PROP", &[])]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

struct SkipAudio {
    cursor: Cursor<Vec<u8>>,
    forbidden: std::ops::Range<u64>,
    read: usize,
}

impl Read for SkipAudio {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        let end = start + buffer.len() as u64;
        assert!(
            end <= self.forbidden.start || start >= self.forbidden.end,
            "les données audio ont été lues"
        );
        let length = self.cursor.read(buffer)?;
        self.read += length;
        Ok(length)
    }
}

impl Seek for SkipAudio {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

#[test]
fn skips_large_payload_and_handles_nonzero_start() {
    let mut bytes = vec![0; 37];
    bytes.extend(file(&[
        chunk(b"DSD ", &vec![0; 1_000_000]),
        property(b"DSD "),
    ]));
    let mut source = SkipAudio {
        cursor: Cursor::new(bytes),
        forbidden: 65..1_000_065,
        read: 0,
    };
    source.seek(SeekFrom::Start(37)).unwrap();
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Dsd
    );
    assert_eq!(source.read, 61); // 16 + data(12) + PROP(12+4) + CMPR(12+5).
}

#[test]
fn shares_the_chunk_budget_between_top_level_and_properties() {
    let mut properties = b"SND ".to_vec();
    for _ in 0..MAX_CHUNKS - 1 {
        properties.extend(chunk(b"JUNK", &[]));
    }
    properties.extend(chunk(b"CMPR", b"DST \0"));
    let bytes = file(&[chunk(b"PROP", &properties), property(b"DSD ")]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Unknown
    );
}
