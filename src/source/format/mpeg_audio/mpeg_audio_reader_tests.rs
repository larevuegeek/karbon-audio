use super::*;
use std::io::Cursor;

/// MPEG-1 layer III, 128 kbit/s, 44,1 kHz, stéréo : 417 octets (418 avec remplissage).
const HEADER: [u8; 4] = [0xFF, 0xFB, 0x90, 0x00];

/// Trame silencieuse (information annexe et données nulles).
fn silent_frame() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&HEADER);
    frame
}

/// Trame Info avec extension LAME : `frames` trames, délai et remplissage de l'encodeur.
fn info_frame(frames: u32, delay: u32, padding: u32, valid_crc: bool) -> Vec<u8> {
    let mut frame = silent_frame();
    let mut position = 4 + 32;
    let mut put = |bytes: &[u8]| {
        frame[position..position + bytes.len()].copy_from_slice(bytes);
        position += bytes.len();
    };
    put(b"Info");
    put(&0x0Fu32.to_be_bytes());
    put(&frames.to_be_bytes());
    put(&(frames * 417).to_be_bytes());
    put(&[0u8; 100]);
    put(&50u32.to_be_bytes());
    put(b"LAME3.100");
    put(&[0; 2 + 4 + 2 + 2 + 1 + 1]);
    let trim = (delay << 12) | padding;
    put(&[(trim >> 16) as u8, (trim >> 8) as u8, trim as u8]);
    put(&[0; 1 + 1 + 2 + 4 + 2]);
    let crc_position = position;
    let crc = crc16_arc(&frame[..crc_position]) ^ u16::from(!valid_crc);
    frame[crc_position..crc_position + 2].copy_from_slice(&crc.to_be_bytes());
    frame
}

fn id3v2(content: usize) -> Vec<u8> {
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend_from_slice(&[0, 0, (content >> 7) as u8 & 0x7F, content as u8 & 0x7F]);
    tag.resize(10 + content, 0);
    tag
}

fn open(bytes: Vec<u8>) -> MpegAudioReader {
    MpegAudioReader::open(Box::new(Cursor::new(bytes))).unwrap()
}

#[test]
fn computes_the_lame_tag_checksum() {
    // Valeur de contrôle classique du CRC-16/ARC.
    assert_eq!(crc16_arc(b"123456789"), 0xBB3D);
}

#[test]
fn reads_xing_and_lame_fields_and_rejects_a_bad_checksum() {
    let header = FrameHeader::parse(u32::from_be_bytes(HEADER)).unwrap();
    let info = read_info_tag(&info_frame(1000, 576, 1200, true), &header).unwrap();
    assert_eq!(info.xing_frames, Some(1000));
    assert_eq!((info.delay, info.padding), (576 + 529, 1200 - 529));
    assert!(info.xing_toc.is_some());
    // CRC faux : l'en-tête Xing reste valable, pas l'extension LAME.
    let info = read_info_tag(&info_frame(1000, 576, 1200, false), &header).unwrap();
    assert_eq!(
        (info.xing_frames, info.delay, info.padding),
        (Some(1000), 0, 0)
    );
    // Une trame audio ordinaire n'est pas une trame d'information.
    assert!(read_info_tag(&silent_frame(), &header).is_none());
    let mut audio = info_frame(1000, 576, 1200, true);
    audio[10] = 1;
    assert!(
        read_info_tag(&audio, &header).is_none(),
        "information annexe non nulle"
    );
}

#[test]
fn reads_the_vbri_frame_count() {
    let header = FrameHeader::parse(u32::from_be_bytes(HEADER)).unwrap();
    let mut frame = silent_frame();
    frame[36..40].copy_from_slice(b"VBRI");
    frame[40..42].copy_from_slice(&1u16.to_be_bytes());
    frame[50..54].copy_from_slice(&321u32.to_be_bytes());
    assert_eq!(read_vbri_tag(&frame, &header), Some(321));
    frame[41] = 2;
    assert_eq!(read_vbri_tag(&frame, &header), None, "version inconnue");
}

#[test]
fn skips_id3v2_junk_and_trailing_tags() {
    let mut bytes = id3v2(300);
    bytes.extend_from_slice(&[0x00, 0xFF, 0xFB, 0x12, 0x34]);
    for _ in 0..5 {
        bytes.extend_from_slice(&silent_frame());
    }
    // ID3v1 contenant un faux en-tête qui ne doit pas être lu comme trame.
    let mut tag = vec![0u8; 128];
    tag[..3].copy_from_slice(b"TAG");
    tag[10..14].copy_from_slice(&HEADER);
    bytes.extend_from_slice(&tag);
    let mut reader = open(bytes);
    assert_eq!(reader.audio_offset(), 310 + 5);
    let mut offsets = Vec::new();
    while let Some(frame) = reader.next_frame().unwrap() {
        offsets.push(frame.offset);
    }
    assert_eq!(
        offsets,
        (0..5).map(|index| 315 + 417 * index).collect::<Vec<u64>>()
    );
}

#[test]
fn takes_delay_and_length_from_the_info_frame_and_skips_it() {
    let mut bytes = info_frame(3, 576, 1200, true);
    for _ in 0..3 {
        bytes.extend_from_slice(&silent_frame());
    }
    let mut reader = open(bytes);
    assert_eq!(reader.audio_offset(), 417);
    assert_eq!(reader.info().delay, 1105);
    let mut count = 0;
    while reader.next_frame().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 3);
}

#[test]
fn ignores_a_lone_header_not_followed_by_a_similar_frame() {
    // Faux en-tête mono, suivi d'un en-tête stéréo : la lecture stricte l'écarte.
    let mut bytes = vec![0xFF, 0xFB, 0x90, 0xC0];
    bytes.resize(417, 0);
    for _ in 0..3 {
        bytes.extend_from_slice(&silent_frame());
    }
    let reader = open(bytes);
    assert_eq!(reader.audio_offset(), 417);
    assert_eq!(reader.first_header().channels(), 2);
}

#[test]
fn rejects_streams_without_frames_and_survives_truncation() {
    assert!(MpegAudioReader::open(Box::new(Cursor::new(vec![0u8; 5000]))).is_err());
    assert!(MpegAudioReader::open(Box::new(Cursor::new(Vec::new()))).is_err());
    let mut bytes = silent_frame();
    bytes.extend_from_slice(&silent_frame());
    bytes.extend_from_slice(&silent_frame()[..200]);
    let mut reader = open(bytes);
    let mut count = 0;
    while reader.next_frame().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 2, "trame tronquée en fin de fichier ignorée");
}

#[test]
fn detects_free_format_streams() {
    // Débit libre (indice 0), 44,1 kHz, trames de 700 octets.
    let mut bytes = Vec::new();
    for _ in 0..4 {
        let mut frame = vec![0u8; 700];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x00, 0x00]);
        bytes.extend_from_slice(&frame);
    }
    let mut reader = open(bytes);
    let frame = reader.next_frame().unwrap().unwrap();
    assert_eq!(frame.header.frame_len, 700);
    let mut count = 1;
    while reader.next_frame().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 4);
}
