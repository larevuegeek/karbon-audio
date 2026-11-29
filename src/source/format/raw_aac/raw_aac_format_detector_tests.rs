use super::*;

/// En-tête ADTS sans CRC : LC 44,1 kHz stéréo, trame de `length` octets.
fn adts(length: usize) -> [u8; 7] {
    let mut header = [0xFF, 0xF1, 0x50, 0x80, 0, 0, 0xFC];
    header[3] |= ((length >> 11) & 0x03) as u8;
    header[4] = ((length >> 3) & 0xFF) as u8;
    header[5] = (((length & 0x07) << 5) as u8) | 0x1F;
    header
}

#[test]
fn parses_adts_headers_and_rejects_mpeg_audio() {
    let header = parse_adts_header(&adts(371)).unwrap();
    assert_eq!((header.object_type, header.sample_rate(), header.channel_configuration), (2, 44_100, 2));
    assert_eq!((header.frame_length, header.header_length), (371, 7));
    assert_eq!(header.audio_specific_config(), [0x12, 0x10]);
    // MPEG-1 Layer III (layer 01) : pas un en-tête ADTS.
    assert!(parse_adts_header(&[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0]).is_none());
    // Fréquence réservée, longueur plus courte que l'en-tête.
    assert!(parse_adts_header(&[0xFF, 0xF1, 0x7C, 0x80, 0, 0, 0xFC]).is_none());
    assert!(parse_adts_header(&adts(5)).is_none());
    assert_eq!(detect_raw_aac_format(&adts(371)), AudioFormatResult::Candidate(AudioFileFormat::RawAac));
    assert_eq!(detect_raw_aac_format(b"ADIF\0\0\0\0"), AudioFormatResult::Detected(AudioFileFormat::RawAac));
}

#[test]
fn confirms_only_coherent_frame_sequences() {
    let mut stream = Vec::new();
    for length in [300, 280, 310] {
        stream.extend_from_slice(&adts(length));
        stream.resize(stream.len() + length - 7, 0x21);
    }
    assert!(has_adts_sequence(&stream));
    // Deuxième en-tête décalé : pas de suite.
    let mut broken = stream.clone();
    broken[300] = 0x00;
    assert!(!has_adts_sequence(&broken));
}
