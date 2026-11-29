use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
use std::io::Cursor;

/// En-tête de bloc : taille des sous-blocs, octets hauts des indices, durée, indice, drapeaux.
fn header(data_len: u32, version: u16, high: [u8; 2], total: u32, index: u32, samples: u32, flags: u32) -> Vec<u8> {
    let mut bytes = b"wvpk".to_vec();
    bytes.extend((data_len + 24).to_le_bytes());
    bytes.extend(version.to_le_bytes());
    bytes.extend(high);
    bytes.extend(total.to_le_bytes());
    bytes.extend(index.to_le_bytes());
    bytes.extend(samples.to_le_bytes());
    bytes.extend(flags.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes
}

#[test]
fn parses_block_headers() {
    let parsed = BlockHeader::parse(&header(100, 0x410, [1, 2], 5, 7, 4410, INITIAL_BLOCK | FINAL_BLOCK | 9 << 23)).unwrap();
    assert_eq!(parsed.len, 132);
    assert_eq!(parsed.block_index, (1 << 32) | 7);
    // Durée sur 40 bits : chaque unité haute vaut 2³² − 1.
    assert_eq!(parsed.total_samples, Some(2 * (u64::from(u32::MAX)) + 5));
    assert_eq!(parsed.indexed_sample_rate(), Some(44_100));
    assert!(parsed.is_initial() && parsed.is_final() && !parsed.is_dsd());
    assert_eq!(parsed.channels(), 2);

    assert_eq!(BlockHeader::parse(&header(0, 0x410, [0, 0], u32::MAX, 0, 1, 15 << 23)).unwrap().total_samples, None);
    assert_eq!(BlockHeader::parse(&header(0, 0x410, [0, 0], 0, 0, 1, 15 << 23)).unwrap().indexed_sample_rate(), None);
    // Version hors plage, taille impaire.
    assert!(BlockHeader::parse(&header(0, 0x401, [0, 0], 0, 0, 0, 0)).is_none());
    assert!(BlockHeader::parse(&header(1, 0x410, [0, 0], 0, 0, 0, 0)).is_none());
    assert!(BlockHeader::parse(&header(0, 0x410, [0, 0], 0, 0, 0, 0)[..31]).is_none());
}

#[test]
fn walks_metadata_sub_blocks() {
    let mut data = vec![0x02, 1, 0xAA, 0xBB];
    // Taille impaire : 3 octets utiles dans 2 mots.
    data.extend([0x40 | 0x05, 2, 1, 2, 3, 0]);
    // Grande taille sur 3 octets.
    data.extend([0x80 | 0x0A, 0x80, 0x01, 0x00]);
    data.extend(vec![7; 0x180 * 2]);
    // Sous-bloc tronqué : la lecture s'arrête.
    data.extend([0x0B, 9, 1]);
    let blocks: Vec<_> = sub_blocks(&data).collect();
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0], (0x02, [0xAA, 0xBB].as_slice()));
    assert_eq!(blocks[1], (0x05, [1, 2, 3].as_slice()));
    assert_eq!((blocks[2].0, blocks[2].1.len()), (0x0A, 0x300));
}

#[test]
fn reads_stream_characteristics() {
    // 6 canaux, masque 5.1, fréquence non indexée de 37 800 Hz.
    let mut data = vec![ID_CHANNEL_INFO, 2, 6, 0x3F, 0, 0];
    data.extend([ID_SAMPLE_RATE | 0x40, 2, 0xA8, 0x93, 0x00, 0]);
    let first = BlockHeader::parse(&header(12, 0x410, [0, 0], 1000, 0, 100, INITIAL_BLOCK | 1 | 15 << 23)).unwrap();
    let second = BlockHeader::parse(&header(0, 0x410, [0, 0], 1000, 0, 100, 1 | 15 << 23)).unwrap();
    let info = stream_info(&[(first, &data), (second, &[])], None).unwrap();
    assert_eq!(info.channels, 6);
    assert_eq!(info.channel_mask, 0x3F);
    assert_eq!(info.sample_rate, 37_800);
    assert_eq!(info.format, StreamFormat::Int { bytes: 2 });
    assert_eq!(info.total_samples, Some(1000));

    // Sans fréquence : celle du conteneur, ou rien.
    let bare = BlockHeader::parse(&header(0, 0x410, [0, 0], 0, 0, 1, INITIAL_BLOCK | FLOAT_DATA | 3 | 15 << 23)).unwrap();
    assert_eq!(stream_info(&[(bare, &[])], None), None);
    let info = stream_info(&[(bare, &[])], Some(48_000)).unwrap();
    assert_eq!((info.sample_rate, info.channels, info.format), (48_000, 2, StreamFormat::Float));

    // DSD : octets par seconde × 2^puissance, un échantillon par bit.
    let dsd = BlockHeader::parse(&header(4, 0x410, [0, 0], 0, 0, 1, INITIAL_BLOCK | DSD_FLAG | 9 << 23)).unwrap();
    let info = stream_info(&[(dsd, &[ID_DSD_BLOCK, 1, 3, 0])], None).unwrap();
    assert_eq!((info.sample_rate, info.format), (2_822_400, StreamFormat::Dsd));
}

#[test]
fn detects_wavpack_files() {
    let block = header(0, 0x407, [0, 0], 0, 0, 0, 0);
    assert_eq!(detect_audio_format(&block[..16]), AudioFormatResult::Detected(AudioFileFormat::WavPack));
    assert_eq!(detect_audio_format(&block), AudioFormatResult::Detected(AudioFileFormat::WavPack));
    assert_eq!(detect_audio_format(&header(0, 0x300, [0, 0], 0, 0, 0, 0)[..16]), AudioFormatResult::Unknown);
    assert_eq!(detect_audio_format(&block[..6]), AudioFormatResult::NeedMoreData { minimum_len: 10 });

    let analysis = read_audio_analysis_from(Cursor::new(block)).unwrap();
    assert_eq!(analysis.format, AudioFormatResult::Detected(AudioFileFormat::WavPack));
    assert_eq!(analysis.codec, AudioCodec::WavPack);
}
