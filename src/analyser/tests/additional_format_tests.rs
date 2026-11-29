use crate::analyser::*;
use crate::source::codec::{AudioCodec, detect_audio_codec};
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format, expect_audio_format};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

// Préfixes relevés dans le rapport ; le contenu audio n'est pas reconstitué.
const APE: [u8; 16] = [
    0x4D, 0x41, 0x43, 0x20, 0x96, 0x0F, 0, 0, 0x34, 0, 0, 0, 0x18, 0, 0, 0,
];
const DTS: [u8; 16] = [
    0x7F, 0xFE, 0x80, 0x01, 0xFC, 0x3C, 0x3E, 0xD2, 0x75, 0xE0, 0x0D, 0x3B, 0x80, 0x09, 0x7B, 0xDE,
];
const AC3: [u8; 16] = [
    0x0B, 0x77, 0x0D, 0x7B, 0x1E, 0x40, 0xEB, 0xF8, 0x40, 0x3E, 0x95, 0x5E, 0x59, 0x65, 0x96, 0x5F,
];

fn swap_words(mut bytes: Vec<u8>) -> Vec<u8> {
    for pair in bytes.chunks_exact_mut(2) {
        pair.swap(0, 1);
    }
    bytes
}

fn packed_dts() -> Vec<u8> {
    let bits: Vec<_> = DTS[..12]
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| (byte >> bit) & 1))
        .collect();
    let mut bytes = Vec::new();
    for (index, group) in bits.chunks(14).enumerate() {
        let mut word = group
            .iter()
            .fold(0u16, |value, bit| (value << 1) | u16::from(*bit));
        word <<= 14 - group.len();
        if index == 1 {
            word |= 0xC000;
        } // Deux bits de bourrage du mot de synchro.
        bytes.extend(word.to_be_bytes());
    }
    bytes.resize(16, 0);
    bytes
}

fn ac3_sequence(header: &[u8], lengths: [usize; 2], total: usize) -> Vec<u8> {
    let mut bytes = vec![0; total];
    for position in [0, lengths[0], lengths[0] + lengths[1]] {
        bytes[position..position + header.len()].copy_from_slice(header);
    }
    bytes
}

#[test]
fn identifies_ape_and_all_four_dts_core_packings_from_the_initial_16_bytes() {
    let packed = packed_dts();
    assert_eq!(&packed[..4], &[0x1F, 0xFF, 0xE8, 0]);
    for (header, format, codec) in [
        (APE.to_vec(), AudioFileFormat::Ape, AudioCodec::Ape),
        (DTS.to_vec(), AudioFileFormat::Dts, AudioCodec::Dts),
        (
            swap_words(DTS.to_vec()),
            AudioFileFormat::Dts,
            AudioCodec::Dts,
        ),
        (packed.clone(), AudioFileFormat::Dts, AudioCodec::Dts),
        (swap_words(packed), AudioFileFormat::Dts, AudioCodec::Dts),
    ] {
        let mut bytes = vec![0; 100_000];
        bytes[..16].copy_from_slice(&header);
        let mut source = Cursor::new(bytes);
        assert_eq!(
            read_audio_analysis_from(&mut source).unwrap(),
            AudioAnalysis {
                format: AudioFormatResult::Detected(format),
                codec,
            }
        );
        assert_eq!(source.position(), 16);
    }
    let mut second_dts = DTS;
    second_dts[6..9].copy_from_slice(&[0x7D, 0xC2, 0x77]);
    assert_eq!(
        detect_audio_format(&second_dts),
        AudioFormatResult::Detected(AudioFileFormat::Dts)
    );
}

#[test]
fn recognizes_legacy_ape_and_keeps_unknown_versions_provisional() {
    let mut header = *b"MAC \0\0\0\0\0\0\0\0\0\0\0\0";
    header[4..6].copy_from_slice(&3970u16.to_le_bytes());
    header[6..8].copy_from_slice(&2000u16.to_le_bytes());
    header[10..12].copy_from_slice(&2u16.to_le_bytes());
    header[12..16].copy_from_slice(&44_100u32.to_le_bytes());
    assert_eq!(
        detect_audio_format(&header),
        AudioFormatResult::Detected(AudioFileFormat::Ape)
    );
    let mut future = APE;
    future[4..6].copy_from_slice(&4000u16.to_le_bytes());
    assert_eq!(
        read_audio_analysis_from(Cursor::new(future)).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Candidate(AudioFileFormat::Ape),
            codec: AudioCodec::Ape,
        }
    );
}

#[test]
fn refuses_inconsistent_ape_sizes_and_dts_fields() {
    for (index, value) in [(6, 1), (8, 51), (12, 23)] {
        let mut header = APE;
        header[index] = value;
        assert_eq!(detect_audio_format(&header), AudioFormatResult::Unknown);
    }
    // (indice de bit, longueur, valeur invalide) dans le layout DTS normalisé.
    for (offset, count, value) in [
        (33, 5, 0u32),
        (39, 7, 14),
        (46, 14, 94),
        (60, 6, 63),
        (66, 4, 0),
        (75, 1, 1),
        (85, 2, 3),
    ] {
        let mut header = DTS;
        for bit in 0..count {
            let position = offset + bit;
            let mask = 1 << (7 - position % 8);
            if (value >> (count - 1 - bit)) & 1 == 1 {
                header[position / 8] |= mask;
            } else {
                header[position / 8] &= !mask;
            }
        }
        assert_eq!(detect_audio_format(&header), AudioFormatResult::Unknown);
        assert_eq!(detect_audio_codec(&header), AudioCodec::Unknown);
    }
}

#[test]
fn isolated_ac3_remains_a_candidate_and_three_headers_confirm_it_in_either_byte_order() {
    assert_eq!(
        detect_audio_format(&AC3),
        AudioFormatResult::Candidate(AudioFileFormat::Ac3)
    );
    assert_eq!(
        read_audio_analysis_from(Cursor::new(AC3)).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Candidate(AudioFileFormat::Ac3),
            codec: AudioCodec::Ac3,
        }
    );
    for header in [AC3.to_vec(), swap_words(AC3.to_vec())] {
        let mut source = Cursor::new(ac3_sequence(&header, [1792, 1792], 100_000));
        assert_eq!(
            read_audio_analysis_from(&mut source).unwrap(),
            AudioAnalysis {
                format: AudioFormatResult::Detected(AudioFileFormat::Ac3),
                codec: AudioCodec::Ac3,
            }
        );
        assert_eq!(source.position(), 8192);
    }
}

#[test]
fn ac3_confirmation_accepts_44100_padding_and_the_largest_32khz_frames() {
    let mut header = AC3;
    header[4] = 0x40; // 32 kbit/s, 44,1 kHz, 138 octets sans padding.
    let mut bytes = ac3_sequence(&header, [138, 140], 1024);
    bytes[138 + 4] = 0x41; // Deuxième trame : 140 octets.
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().format,
        AudioFormatResult::Detected(AudioFileFormat::Ac3)
    );
    header[4] = 0xA4; // 640 kbit/s, 32 kHz, 3840 octets.
    let bytes = ac3_sequence(&header, [3840, 3840], 8192);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().format,
        AudioFormatResult::Detected(AudioFileFormat::Ac3)
    );
}

#[test]
fn ac3_requires_three_complete_compatible_headers_within_the_window() {
    let bytes = ac3_sequence(&AC3, [1792, 1792], 10_000);
    for end in [16, 1792 + 8, 3584 + 7] {
        assert_eq!(
            read_audio_analysis_from(Cursor::new(&bytes[..end]))
                .unwrap()
                .format,
            AudioFormatResult::Candidate(AudioFileFormat::Ac3)
        );
    }
    let mut incompatible = bytes.clone();
    incompatible[1792 + 5] = 9 << 3; // Changement de version/fréquence effective.
    assert_eq!(
        read_audio_analysis_from(Cursor::new(incompatible))
            .unwrap()
            .format,
        AudioFormatResult::Candidate(AudioFileFormat::Ac3)
    );
    let mut bytes = vec![0; 100_000];
    bytes[..16].copy_from_slice(&AC3);
    for position in [8192, 9984, 11_776] {
        bytes[position..position + 16].copy_from_slice(&AC3);
    }
    let mut source = Cursor::new(bytes);
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().format,
        AudioFormatResult::Candidate(AudioFileFormat::Ac3)
    );
    assert_eq!(source.position(), 8192);
}

#[test]
fn does_not_mislabel_eac3_reserved_ac3_fields_or_dts_hd_only_as_supported_codecs() {
    for (index, value) in [
        (4, 0xC0),
        (4, 0x26),
        (5, 11 << 3),
        (5, 16 << 3),
        (5, 31 << 3),
    ] {
        let mut header = AC3;
        header[index] = value;
        assert_eq!(detect_audio_format(&header), AudioFormatResult::Unknown);
        assert_eq!(detect_audio_codec(&header), AudioCodec::Unknown);
    }
    assert_eq!(
        detect_audio_format(b"\x64\x58\x20\x25\0\0\0\0\0\0\0\0\0\0\0\0"),
        AudioFormatResult::Unknown
    );
}

#[test]
fn reports_partial_signatures_without_panicking_or_confirming_a_truncated_prefix() {
    for header in [
        APE.to_vec(),
        DTS.to_vec(),
        packed_dts(),
        AC3.to_vec(),
        swap_words(AC3.to_vec()),
    ] {
        for length in 0..4 {
            let _ = detect_audio_format(&header[..length]);
        }
        let minimum = match &header[..4] {
            b"MAC " => 16,
            [0x1F, 0xFF, 0xE8, 0] => 14,
            [0x7F, 0xFE, 0x80, 1] => 12,
            _ => 8,
        };
        assert!(matches!(
            detect_audio_format(&header[..minimum - 1]),
            AudioFormatResult::NeedMoreData { .. }
        ));
        assert_eq!(
            read_audio_analysis_from(Cursor::new(&header[..minimum - 1]))
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

#[test]
fn newly_recognized_streams_do_not_scan_embedded_wave_or_mpeg_headers() {
    for (prefix, expected) in [
        (APE, AudioFileFormat::Ape),
        (DTS, AudioFileFormat::Dts),
        (AC3, AudioFileFormat::Ac3),
    ] {
        let mut bytes = vec![0; 100_000];
        bytes[..16].copy_from_slice(&prefix);
        bytes[32..48].copy_from_slice(b"RIFF\x26\0\0\0WAVEfmt ");
        for position in [100, 1144, 2188] {
            bytes[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0]);
        }
        let result = read_audio_analysis_from(Cursor::new(bytes)).unwrap().format;
        let expected = if expected == AudioFileFormat::Ac3 {
            AudioFormatResult::Candidate(expected)
        } else {
            AudioFormatResult::Detected(expected)
        };
        assert_eq!(result, expected);
    }
}

struct CountedSource {
    inner: Cursor<Vec<u8>>,
    read: usize,
}
impl Read for CountedSource {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count;
        Ok(count)
    }
}
impl Seek for CountedSource {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

#[test]
fn skips_large_id3_before_each_new_format_without_reading_its_metadata() {
    let offset = 2_187_931;
    let ac3 = ac3_sequence(&AC3, [1792, 1792], 100_000);
    for (payload, format, codec, expected_read) in [
        (APE.to_vec(), AudioFileFormat::Ape, AudioCodec::Ape, 32),
        (DTS.to_vec(), AudioFileFormat::Dts, AudioCodec::Dts, 32),
        (ac3, AudioFileFormat::Ac3, AudioCodec::Ac3, 16 + 8192),
    ] {
        let mut bytes = b"ID3\x03\0\0\x01\x05\x45\x11".to_vec();
        bytes.resize(offset, 0);
        bytes.extend(payload);
        let mut source = CountedSource {
            inner: Cursor::new(bytes),
            read: 0,
        };
        assert_eq!(
            read_audio_analysis_from(&mut source).unwrap(),
            AudioAnalysis {
                format: AudioFormatResult::Detected(format),
                codec,
            }
        );
        assert_eq!(source.read, expected_read);
    }
}

#[test]
fn extension_hints_are_case_insensitive_and_do_not_override_the_bytes() {
    assert_eq!(expect_audio_format("test.APE"), AudioFileFormat::Ape);
    assert_eq!(expect_audio_format("test.DTS"), AudioFileFormat::Dts);
    assert_eq!(expect_audio_format("test.Ac3"), AudioFileFormat::Ac3);
    assert_eq!(
        detect_audio_format(b"this is ordinary text"),
        AudioFormatResult::Unknown
    );
}
