use super::*;
use std::io::Cursor;

const MPEG: &[u8] = &[
    0xFF, 0xFB, 0xE0, 0x64, 0, 15, 240, 0, 0, 105, 0, 0, 0, 8, 0, 0,
];
const FLAC: &[u8] = b"fLaC\0\0\0\x22\x10\0\x10\0\0\0\0\0";

fn sofa_fixture() -> Vec<u8> {
    // Fichier témoin reconstitué à partir des positions et octets du diagnostic,
    // pas une copie du fichier réel ni une validation de son contenu audio.
    let mut file = vec![0; 100_000];
    file[..10].copy_from_slice(b"ID3\x03\0\0\0\x01\x68\x6D");
    file[29_815..29_819].copy_from_slice(&[0x06, 0x72, 0x80, 0]);
    file[29_913..29_917].copy_from_slice(&[0xFF, 0xFF, 0x8A, 0x38]);
    file[30_301..30_305].copy_from_slice(&[0, 0, 0x41, 0x80]);
    for position in [30_849, 31_893, 32_937] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    file
}

#[test]
fn resynchronizes_using_the_header_positions_observed_in_sofa() {
    let mut source = Cursor::new(sofa_fixture());
    assert_eq!(
        read_audio_format_from(&mut source).unwrap(),
        AudioFormatResult::Detected(AudioFileFormat::MpegAudio)
    );
    assert_eq!(source.position(), 29_815 + 65_536);
}

#[test]
fn codec_comes_from_the_retained_sequence_instead_of_the_false_layer_i_candidate() {
    let analysis = read_audio_analysis_from(Cursor::new(sofa_fixture())).unwrap();
    assert_eq!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::MpegAudio)
    );
    assert_eq!(analysis.codec, AudioCodec::Mp3);
}

#[test]
fn identifies_each_mpeg_layer_and_keeps_layer_iii_across_versions() {
    for (header, expected_codec) in [
        ([0xFF, 0xFF, 0x8A, 0x38], AudioCodec::Mp1),
        ([0xFF, 0xFD, 0x80, 0], AudioCodec::Mp2),
        ([0xFF, 0xFB, 0xE0, 0x04], AudioCodec::Mp3),
        ([0xFF, 0xF3, 0x80, 0], AudioCodec::Mp3),
        ([0xFF, 0xE3, 0x80, 0], AudioCodec::Mp3),
        ([0xFF, 0xFB, 0, 0], AudioCodec::Mp3), // Free format : layer lisible.
    ] {
        assert_eq!(detect_audio_codec(&header), expected_codec);
    }
}

#[test]
fn refuses_codec_identification_from_truncated_or_invalid_mpeg_headers() {
    for header in [
        &b"fLaC\0\0\0\x21"[..], // Longueur STREAMINFO incorrecte.
        &b"ID3\x03\0\0\0\0\0\0"[..],
        &[0xFF, 0xFB, 0xE0][..],
        &[0xFF, 0xEB, 0xE0, 0][..], // Version réservée.
        &[0xFF, 0xF9, 0xE0, 0][..], // Layer réservé.
        &[0xFF, 0xFB, 0xF0, 0][..], // Débit interdit.
        &[0xFF, 0xFB, 0xEC, 0][..], // Fréquence réservée.
    ] {
        assert_eq!(detect_audio_codec(header), AudioCodec::Unknown);
    }
}

#[test]
fn identifying_the_layer_does_not_promote_an_initial_candidate() {
    let mut file = b"ID3\x03\0\0\0\0\0\x04tags".to_vec();
    file.extend_from_slice(MPEG);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(file)).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Candidate(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp3,
        }
    );
}

#[test]
fn confirms_an_initial_candidate_from_three_headers_within_8_kib() {
    let mut file = vec![0; 100_000];
    for position in [0, 1044, 2088] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    let mut source = Cursor::new(file);
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp3,
        }
    );
    assert_eq!(source.position(), 8192);
}

#[test]
fn two_headers_do_not_confirm_an_initial_candidate() {
    let mut file = vec![0; 2088]; // Le troisième en-tête manque.
    for position in [0, 1044] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    );
}

#[test]
fn candidate_confirmation_does_not_search_beyond_8_kib() {
    let mut file = vec![0; 100_000];
    for position in [0, 8192, 9236, 10_280] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    let mut source = Cursor::new(file);
    assert_eq!(
        read_audio_format_from(&mut source).unwrap(),
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    );
    assert_eq!(source.position(), 8192);
}

#[test]
fn free_format_remains_provisional_without_reading_a_confirmation_window() {
    let mut file = vec![0; 100_000];
    file[..4].copy_from_slice(&[0xFF, 0xFB, 0, 0]);
    let mut source = Cursor::new(file);
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Candidate(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp3,
        }
    );
    assert_eq!(source.position(), 16);
}

#[test]
fn identifies_native_flac_without_reading_more_than_the_initial_header() {
    let mut source = Cursor::new(FLAC);
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::Flac),
            codec: AudioCodec::Flac,
        }
    );
    assert_eq!(source.position(), 16);
    assert_eq!(detect_audio_codec(b"fLaC\x80\0\0\x22"), AudioCodec::Flac);
}

#[test]
fn wave_prefix_alone_does_not_identify_the_codec_without_reading_fmt() {
    assert_eq!(
        detect_audio_codec(b"RIFF\x26\0\0\0WAVEfmt "),
        AudioCodec::Unknown
    );
}

#[test]
fn utf16_text_from_logs_is_no_longer_reported_as_layer_i_audio() {
    for text in [
        "Exact Audio Copy\r\nRapport d'extraction",
        ";\r\n;-----[Nirvana] In Utero",
        "              Info\r\n",
        "dBpoweramp CD Ripper",
    ] {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend(unit.to_le_bytes());
        }
        let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(
            analysis,
            AudioAnalysis {
                format: AudioFormatResult::Unknown,
                codec: AudioCodec::Unknown
            }
        );
    }
}

#[test]
fn rejects_the_five_distinct_prefixes_observed_in_the_46_text_candidates() {
    // Préfixes reconstitués du rapport, pas les contenus complets des fichiers.
    for text in ["       ", ";\r\n;--[", "Exact A", "Samanth", "dBpower"] {
        let mut header = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            header.extend(unit.to_le_bytes());
        }
        assert_eq!(header.len(), 16);
        assert_eq!(
            read_audio_analysis_from(Cursor::new(header)).unwrap(),
            AudioAnalysis {
                format: AudioFormatResult::Unknown,
                codec: AudioCodec::Unknown,
            }
        );
    }
}

#[test]
fn genuine_layer_i_starting_with_ff_fe_is_confirmed_before_the_text_heuristic() {
    let mut bytes = b"A\0".repeat(1000);
    // MPEG-1 Layer I, CRC, 160 kbit/s, 48 kHz : longueur 160 octets.
    for position in [0, 160, 320] {
        bytes[position..position + 4].copy_from_slice(&[0xFF, 0xFE, 0x54, 0]);
    }
    // Même si les octets ressemblent à du texte, les en-têtes cohérents priment.
    assert!(crate::source::codec::mpeg_audio::looks_like_utf16le_text(&bytes));
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap(),
        AudioAnalysis {
            format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
            codec: AudioCodec::Mp1,
        }
    );
}

#[test]
fn ff_fe_alone_does_not_reject_unconfirmed_binary_mpeg_or_free_format() {
    let mut bytes = vec![0xA5; 512];
    bytes[..4].copy_from_slice(&[0xFF, 0xFE, 0x54, 0]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().format,
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    );
    let free = [0xFF, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        read_audio_analysis_from(Cursor::new(free)).unwrap().format,
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    );
}

#[test]
fn finds_three_mpeg_headers_after_a_zero_prefix_without_id3() {
    let mut file = vec![0; 4000];
    for position in [20, 1064, 2108] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Detected(AudioFileFormat::MpegAudio)
    );
}

#[test]
fn does_not_identify_mpeg_from_an_isolated_header_later_in_unknown_data() {
    let mut file = vec![0; 4000];
    file[98..102].copy_from_slice(&[0xFF, 0xFF, 0x8A, 0x38]);
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Unknown
    );
}

#[test]
fn does_not_search_past_64_kib_even_when_audio_exists_later() {
    let mut file = vec![0; 100_000];
    for position in [65_536, 66_580, 67_624] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    let mut source = Cursor::new(file);
    assert_eq!(
        read_audio_format_from(&mut source).unwrap(),
        AudioFormatResult::Unknown
    );
    assert_eq!(source.position(), 65_536);
}

#[test]
fn requires_all_three_headers_to_fit_in_the_search_window() {
    let mut file = vec![0; 100_000];
    for position in [63_446, 64_490, 65_534] {
        file[position..position + 4].copy_from_slice(&[0xFF, 0xFB, 0xE0, 0x04]);
    }
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Unknown
    );
}

#[test]
fn reaches_mpeg_after_the_large_id3_size_observed_in_the_library() {
    let mut file = b"ID3\x03\0\0\x01\x05\x45\x11".to_vec();
    file.resize(2_187_931, 0);
    file.extend_from_slice(MPEG);
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    );
}

#[test]
fn id3_does_not_imply_mpeg() {
    let mut file = b"ID3\x03\0\0\0\0\0\x04tags".to_vec();
    file.extend_from_slice(FLAC);
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Detected(AudioFileFormat::Flac)
    );
}

#[test]
fn skips_the_optional_v24_footer() {
    let mut file = b"ID3\x04\0\x10\0\0\0\x02AB3DI\x04\0\x10\0\0\0\x02".to_vec();
    file.extend_from_slice(MPEG);
    assert_eq!(
        read_audio_format_from(Cursor::new(file)).unwrap(),
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    );
}

#[test]
fn computes_the_offset_from_the_start_of_the_tag() {
    let mut file = b"prefixID3\x03\0\0\0\0\0\0".to_vec();
    file.extend_from_slice(FLAC);
    let mut source = Cursor::new(file);
    source.set_position(6);
    assert_eq!(
        read_audio_format_from(source).unwrap(),
        AudioFormatResult::Detected(AudioFileFormat::Flac)
    );
}

#[test]
fn rejects_truncated_tags_and_missing_audio() {
    for file in [
        &b"ID3\x03\0"[..],
        &b"ID3\x03\0\0\0\0\0\x7Fshort"[..],
        &b"ID3\x03\0\0\0\0\0\0"[..],
    ] {
        assert_eq!(
            read_audio_format_from(Cursor::new(file))
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

#[test]
fn rejects_invalid_id3_header_fields_before_seeking() {
    for file in [
        &b"ID3\x03\0\0\x80\0\0\0"[..], // Taille non synchsafe.
        &b"ID3\x03\0\x10\0\0\0\0"[..], // Drapeau réservé en v2.3.
        &b"ID3\x04\0\x01\0\0\0\0"[..], // Drapeau réservé en v2.4.
        &b"ID3\x04\xFF\0\0\0\0\0"[..], // Révision interdite.
    ] {
        assert_eq!(
            read_audio_format_from(Cursor::new(file))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn reports_an_unsupported_id3_version() {
    assert_eq!(
        read_audio_format_from(Cursor::new(b"ID3\x05\0\0\0\0\0\0"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::Unsupported
    );
}

#[test]
fn skips_id3_v22_and_multiple_initial_tags_without_loading_their_contents() {
    let mut bytes = b"ID3\x02\0\xC0\0\0\0\x10".to_vec();
    bytes.extend([0; 16]);
    bytes.extend_from_slice(b"ID3\x03\0\0\0\0\0\0");
    bytes.extend_from_slice(FLAC);
    assert_eq!(
        read_audio_format_from(Cursor::new(bytes)).unwrap(),
        AudioFormatResult::Detected(AudioFileFormat::Flac)
    );
    let mut bytes = b"ID3\x03\0\0\0\0\0\0".repeat(17);
    bytes.extend_from_slice(FLAC);
    assert_eq!(
        read_audio_format_from(Cursor::new(bytes))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn recognizes_mobile_iso_brands_as_candidates_without_guessing_a_codec() {
    for brand in [b"kddi", b"3g2a", b"3gp6"] {
        let mut bytes = b"\0\0\0\x10ftyp".to_vec();
        bytes.extend(brand);
        bytes.extend([0; 4]);
        assert_eq!(
            detect_audio_format(&bytes),
            AudioFormatResult::Candidate(AudioFileFormat::Mpeg4)
        );
    }
}

#[test]
fn raw_flac_frames_must_start_near_the_beginning() {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Ok(frames) = std::fs::read(manifest.join("tests/audio-corpus/files/flac/uncommon/10 - file starting at frame header.flac")) else {
        return;
    };
    let with_prefix = |length: usize| {
        let mut bytes = vec![0x42u8; length];
        bytes.extend_from_slice(&frames);
        read_audio_analysis_from(std::io::Cursor::new(bytes)).unwrap()
    };
    assert_eq!(with_prefix(100).format, AudioFormatResult::Detected(AudioFileFormat::RawFlac));
    // Fragment FLAC rangé loin dans un autre fichier (archive, recette ReScene) : pas de l'audio.
    assert_eq!(with_prefix(9_000).format, AudioFormatResult::Unknown);
}
