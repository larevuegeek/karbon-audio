use super::*;
use crate::decoder::flac::FlacDecoder;
use crate::decoder::pcm::PcmDecoder;
use crate::decoder::dsd::DsdDecoder;
use crate::encoder::flac::{FlacEncoder, FlacEncoderSettings};
use crate::source::format::dsf::read_dsf_layout;
use crate::source::format::wave::read_wave_layout;
use std::io::{Cursor, Read};

fn tone(frames: usize, channels: usize, bits: u8) -> Vec<Vec<i32>> {
    let amplitude = ((1i64 << (bits - 1)) - 1) as f64 * 0.8;
    (0..channels)
        .map(|channel| {
            (0..frames)
                .map(|index| (amplitude * (index as f64 * (0.02 + 0.01 * channel as f64)).sin()).round() as i32)
                .collect()
        })
        .collect()
}

fn flac_file(planes: &[Vec<i32>], rate: u32, bits: u8) -> Vec<u8> {
    let mut settings = FlacEncoderSettings::new(rate, planes.len() as u16, bits);
    settings.total_frames = Some(planes[0].len() as u64);
    let mut encoder = FlacEncoder::new(settings).unwrap();
    let mut output = encoder.header();
    let slices: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
    encoder.write(&slices, &mut output).unwrap();
    encoder.finish(&mut output);
    let info = encoder.finished_stream_info();
    output[8..42].copy_from_slice(&info);
    output
}

/// Transcode entièrement et applique l'en-tête final, comme pour un fichier.
fn transcode(decoder: Box<dyn AudioDecoder>, options: TranscodeOptions) -> Vec<u8> {
    let mut transcoder = Transcoder::new(decoder, options).unwrap();
    let mut bytes = Vec::new();
    transcoder.read_to_end(&mut bytes).unwrap();
    let (offset, header) = transcoder.final_header().unwrap();
    bytes[offset as usize..offset as usize + header.len()].copy_from_slice(&header);
    bytes
}

fn decode_all(mut decoder: Box<dyn AudioDecoder>) -> Vec<Vec<i32>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    planes
}

fn flac_decoder(bytes: Vec<u8>) -> Box<dyn AudioDecoder> {
    Box::new(FlacDecoder::from_source(Box::new(Cursor::new(bytes))).unwrap())
}

fn wav_decoder(bytes: Vec<u8>) -> Box<dyn AudioDecoder> {
    let mut cursor = Cursor::new(bytes);
    let layout = read_wave_layout(&mut cursor).unwrap();
    Box::new(PcmDecoder::new(Box::new(cursor), layout).unwrap())
}

#[test]
fn same_format_transcoding_is_bit_perfect_in_flac_and_wav() {
    let planes = tone(50_000, 2, 24);
    let source = flac_file(&planes, 96_000, 24);

    let flac = transcode(flac_decoder(source.clone()), TranscodeOptions::new(TranscodeContainer::Flac));
    let decoder = FlacDecoder::from_source(Box::new(Cursor::new(flac.clone()))).unwrap();
    assert_eq!(decoder.stream_info().total_samples, 50_000);
    assert_eq!(decode_all(flac_decoder(flac)), planes);

    let wav = transcode(flac_decoder(source), TranscodeOptions::new(TranscodeContainer::Wav));
    let decoded = wav_decoder(wav);
    assert_eq!(decoded.total_frames(), Some(50_000));
    assert_eq!(decode_all(decoded), planes);
}

#[test]
fn widening_is_exact_and_narrowing_is_dithered_rounding() {
    let planes = tone(20_000, 1, 16);
    let source = flac_file(&planes, 44_100, 16);
    let mut options = TranscodeOptions::new(TranscodeContainer::Flac);
    options.bits = Some(24);
    let wide = decode_all(flac_decoder(transcode(flac_decoder(source), options)));
    assert_eq!(wide[0], planes[0].iter().map(|&value| value << 8).collect::<Vec<_>>());

    let planes = tone(20_000, 1, 24);
    let source = flac_file(&planes, 44_100, 24);
    options.bits = Some(16);
    let narrow = decode_all(flac_decoder(transcode(flac_decoder(source), options)));
    // Dither TPDF : écart d'au plus 1,5 LSB 16 bits par rapport à la valeur exacte.
    for (&value, &original) in narrow[0].iter().zip(&planes[0]) {
        assert!((f64::from(value) - f64::from(original) / 256.0).abs() <= 1.5);
    }
}

#[test]
fn resampling_keeps_duration_and_level() {
    let planes = tone(48_000, 2, 16);
    let source = flac_file(&planes, 48_000, 16);
    let mut options = TranscodeOptions::new(TranscodeContainer::Wav);
    options.sample_rate = Some(44_100);
    let decoded = decode_all(wav_decoder(transcode(flac_decoder(source), options)));
    assert!(decoded[0].len().abs_diff(44_100) <= 1, "{} trames", decoded[0].len());
    let peak = decoded[0][4_000..40_000].iter().map(|value| value.unsigned_abs()).max().unwrap();
    let expected = (32_767.0 * 0.8) as u32;
    assert!(peak.abs_diff(expected) < expected / 100, "crête {peak}");
}

fn dsd_decoder(blocks: usize) -> Box<dyn AudioDecoder> {
    let mut cursor = dsf_silence(blocks);
    let layout = read_dsf_layout(&mut cursor).unwrap();
    Box::new(DsdDecoder::new(Box::new(cursor), layout).unwrap())
}

#[test]
fn dsd_becomes_pcm_88_2_khz_24_bits_by_default() {
    let transcoder = Transcoder::new(dsd_decoder(4), TranscodeOptions::new(TranscodeContainer::Flac)).unwrap();
    assert_eq!((transcoder.sample_rate(), transcoder.bits()), (88_200, 24));
    let decoded = decode_all(flac_decoder(transcode(dsd_decoder(4), TranscodeOptions::new(TranscodeContainer::Flac))));
    // 4 × 4096 octets = 131 072 bits à 2,8224 MHz → environ 4096 trames à 88,2 kHz.
    assert!(decoded[0].len().abs_diff(4_096) <= 2, "{} trames", decoded[0].len());
    // Silence : quelques LSB de dither seulement (24 bits).
    assert!(decoded[0][200..3_800].iter().all(|value| value.abs() < 64));
}

/// DSF minimal : 2 canaux, `blocks` blocs de 4096 octets de silence DSD.
fn dsf_silence(blocks: usize) -> Cursor<Vec<u8>> {
    let data_len = blocks * 2 * 4096;
    let mut file = Vec::new();
    file.extend_from_slice(b"DSD ");
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&((92 + data_len) as u64).to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&52u64.to_le_bytes());
    for value in [1u32, 0, 2, 2, 2_822_400, 1] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&((blocks * 4096 * 8) as u64).to_le_bytes());
    file.extend_from_slice(&4096u32.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&((12 + data_len) as u64).to_le_bytes());
    // 0x96 lu LSB-first = 0x69 MSB-first : motif de silence DSD.
    file.extend(std::iter::repeat_n(0x96u8, data_len));
    Cursor::new(file)
}
