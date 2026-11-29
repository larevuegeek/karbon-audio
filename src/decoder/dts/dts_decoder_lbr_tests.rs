//! DTS Express (LBR) de bout en bout : sonde, disposition, durée, déplacement, robustesse, sur
//! des flux synthétiques sans Core (composantes tonales codées, sans résidus).

use super::super::dts_lbr_test_streams::{
    LbrSpec, TestTone, lbr_component, lbr_stream, lbr_substream,
};
use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use crate::decoder::open_audio_decoder_from;
use std::io::Cursor;

const FRAME: usize = 4096;

fn open_bytes(bytes: Vec<u8>) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap()
}

fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<Vec<f32>> {
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    planes
}

fn peak(plane: &[f32]) -> f32 {
    plane
        .iter()
        .fold(0.0f32, |peak, value| peak.max(value.abs()))
}

#[test]
fn probes_and_decodes_a_raw_express_stream() {
    let spec = LbrSpec::stereo();
    let bytes = lbr_stream(&spec, 1);
    let analysis = read_audio_analysis_from(Box::new(Cursor::new(bytes.clone()))).unwrap();
    assert_eq!(
        analysis.format,
        AudioFormatResult::Detected(AudioFileFormat::Dts)
    );
    assert_eq!(analysis.codec, AudioCodec::Dts);
    let mut decoder = open_bytes(bytes);
    let format = decoder.spec();
    assert_eq!((format.sample_rate, format.channels), (48_000, 2));
    assert_eq!(format.format, SampleFormat::Float);
    assert_eq!(decoder.total_frames(), Some((spec.frames * FRAME) as u64));
    let planes = decode_all(&mut *decoder);
    assert_eq!(planes[0].len(), spec.frames * FRAME);
    assert!(peak(&planes[0][FRAME..]) > 0.01);
    assert!(planes.iter().flatten().all(|value| value.is_finite()));
}

#[test]
fn renders_five_channels_and_the_lfe_in_wave_order() {
    let spec = LbrSpec {
        mask: 0x000F,
        flags: 0x16,
        lfe: Some(3000),
        frames: 4,
        ..LbrSpec::stereo()
    };
    let mut decoder = open_bytes(lbr_stream(&spec, 1));
    assert_eq!(decoder.spec().channels, 6);
    let planes = decode_all(&mut *decoder);
    // L, R, C, LFE, Ls, Rs : mêmes composantes dans les canaux pleine bande (au bruit de
    // remplissage près, propre à chaque canal).
    for plane in [&planes[1], &planes[2], &planes[4], &planes[5]] {
        assert_eq!(plane.len(), planes[0].len());
        assert!(
            plane
                .iter()
                .zip(&planes[0])
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
    }
    assert!(peak(&planes[0][FRAME..]) > 0.01);
    assert!(peak(&planes[3]) > 1e-3);
    assert_ne!(planes[3], planes[0]);
}

#[test]
fn decodes_frames_carrying_only_the_synchronization_after_an_initialization() {
    let spec = LbrSpec::stereo();
    let reference = decode_all(&mut *open_bytes(lbr_stream(&spec, 1)));
    let planes = decode_all(&mut *open_bytes(lbr_stream(&spec, 3)));
    assert_eq!(planes, reference);
    // Trames antérieures à la première initialisation : abandonnées.
    let mut bytes = Vec::new();
    for _ in 0..2 {
        bytes.extend(lbr_substream(&lbr_component(&spec, false)));
    }
    bytes.extend(lbr_stream(&spec, 1));
    let planes = decode_all(&mut *open_bytes(bytes));
    assert_eq!(planes[0].len(), spec.frames * FRAME);
}

#[test]
fn seeks_exactly_in_an_express_stream() {
    let spec = LbrSpec {
        tones: vec![
            TestTone {
                freq: 32 * 7 + 3,
                amp: 31,
                phase: 1,
            },
            TestTone {
                freq: 32 * 40 + 20,
                amp: 26,
                phase: 6,
            },
        ],
        mask: 0x0006,
        flags: 0x14,
        ..LbrSpec::stereo()
    };
    let bytes = lbr_stream(&spec, 1);
    let reference = decode_all(&mut *open_bytes(bytes.clone()));
    let mut decoder = open_bytes(bytes);
    for target in [20_000u64, 0, 1, 4095, 4096, 9000, 12_288, 30_000, 5] {
        assert_eq!(decoder.seek(target).unwrap(), target);
        let block = decoder.next_block().unwrap().unwrap();
        let start = target as usize;
        assert_eq!(block.frames, FRAME - start % FRAME, "cible {target}");
        for (channel, plane) in reference.iter().enumerate() {
            let values = block.float_plane(channel).unwrap();
            // Historique reconstitué par l'amorçage ; seul le bruit de remplissage (≈ 1e-8)
            // diffère après un déplacement.
            for (offset, (&value, &expected)) in values.iter().zip(&plane[start..]).enumerate() {
                assert!(
                    (value - expected).abs() < 1e-6,
                    "cible {target}, canal {channel}, échantillon {offset} : {value} / {expected}"
                );
            }
        }
    }
    assert_eq!(
        decoder.seek(1_000_000).unwrap(),
        (spec.frames * FRAME) as u64
    );
    assert!(decoder.next_block().unwrap().is_none());
}

#[test]
fn rejects_express_streams_beyond_48_khz() {
    let spec = LbrSpec {
        sample_rate_code: 13,
        flags: 0x14,
        ..LbrSpec::stereo()
    };
    let source = Box::new(Cursor::new(lbr_stream(&spec, 1)));
    let error = open_audio_decoder_from(source, DecoderOptions::default())
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}

#[test]
fn never_panics_on_corrupted_express_streams() {
    let spec = LbrSpec {
        mask: 0x000F,
        flags: 0x16,
        lfe: Some(500),
        frames: 6,
        ..LbrSpec::stereo()
    };
    let bytes = lbr_stream(&spec, 2);
    let mut seed = 0x2545_F491u32;
    for round in 0..300 {
        let mut corrupted = bytes.clone();
        for _ in 0..1 + round % 10 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = seed as usize % corrupted.len();
            corrupted[at] ^= (seed >> 24) as u8 | 1;
        }
        if round % 5 == 0 {
            corrupted.truncate(1 + seed as usize % corrupted.len());
        }
        let Ok(mut decoder) =
            open_audio_decoder_from(Box::new(Cursor::new(corrupted)), DecoderOptions::default())
        else {
            continue;
        };
        let channels = usize::from(decoder.spec().channels);
        while let Ok(Some(block)) = decoder.next_block() {
            for channel in 0..channels {
                assert!(
                    block
                        .float_plane(channel)
                        .unwrap()
                        .iter()
                        .all(|value| value.is_finite())
                );
            }
        }
        let _ = decoder.seek(u64::from(seed) % 30_000);
        while let Ok(Some(_)) = decoder.next_block() {}
    }
}
