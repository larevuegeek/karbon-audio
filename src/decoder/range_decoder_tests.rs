use super::*;
use crate::decoder::open_audio_decoder_from;
use crate::encoder::flac::{FlacEncoder, FlacEncoderSettings};
use crate::transcoder::{TranscodeContainer, TranscodeOptions, Transcoder};
use std::io::{Cursor, Read};
use std::path::PathBuf;

/// Échantillons d'un canal : PCM normalisé, ou octets DSD.
#[derive(Debug, Default, PartialEq)]
struct Planes {
    pcm: Vec<Vec<f64>>,
    dsd: Vec<Vec<u8>>,
}

fn collect(decoder: &mut dyn AudioDecoder) -> Planes {
    let mut planes = Planes::default();
    while let Some(block) = decoder.next_block().unwrap() {
        let channels = usize::from(block.spec.channels);
        match block.planes {
            AudioPlanes::Dsd(_) => {
                planes.dsd.resize_with(channels, Vec::new);
                for (channel, plane) in planes.dsd.iter_mut().enumerate() {
                    plane.extend_from_slice(block.dsd_plane(channel).unwrap());
                }
            }
            _ => {
                planes.pcm.resize_with(channels, Vec::new);
                let scale = match block.spec.format {
                    SampleFormat::Int { bits } => (1u64 << (bits - 1)) as f64,
                    _ => 1.0,
                };
                for (channel, plane) in planes.pcm.iter_mut().enumerate() {
                    match block.int_plane(channel) {
                        Some(samples) => plane.extend(samples.iter().map(|&sample| f64::from(sample) / scale)),
                        None => plane.extend(block.float_plane(channel).unwrap().iter().map(|&sample| f64::from(sample))),
                    }
                }
            }
        }
    }
    planes
}

/// Les plages découpées aux trames `cuts` (la dernière jusqu'à la fin), mises bout à bout.
fn joined(open: &dyn Fn() -> Box<dyn AudioDecoder>, cuts: &[u64]) -> Planes {
    let mut joined = Planes::default();
    for (index, &start) in cuts.iter().enumerate() {
        let range = TrackRange::new(start, cuts.get(index + 1).copied());
        let mut decoder = RangeDecoder::new(open(), range).unwrap();
        let expected = decoder.total_frames();
        let part = collect(&mut decoder);
        let frames = part.pcm.first().map(|plane| plane.len() as u64).or_else(|| part.dsd.first().map(|plane| plane.len() as u64 * 8));
        // Durée inconnue du fichier (MP3 sans en-tête Xing) : seule la dernière plage l'ignore.
        if expected.is_some() || index + 1 < cuts.len() {
            assert_eq!(frames, expected, "durée annoncée de la plage {index}");
        }
        joined.pcm.resize_with(part.pcm.len(), Vec::new);
        joined.pcm.iter_mut().zip(part.pcm).for_each(|(target, source)| target.extend(source));
        joined.dsd.resize_with(part.dsd.len(), Vec::new);
        joined.dsd.iter_mut().zip(part.dsd).for_each(|(target, source)| target.extend(source));
    }
    joined
}

fn max_difference(left: &Planes, right: &Planes) -> f64 {
    left.pcm.iter().zip(&right.pcm).flat_map(|(left, right)| left.iter().zip(right).map(|(a, b)| (a - b).abs())).fold(0.0, f64::max)
}

fn tone(frames: usize, channels: usize, bits: u8) -> Vec<Vec<i32>> {
    let amplitude = ((1i64 << (bits - 1)) - 1) as f64 * 0.8;
    (0..channels)
        .map(|channel| (0..frames).map(|index| (amplitude * (index as f64 * (0.02 + 0.01 * channel as f64)).sin()).round() as i32).collect())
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

/// DSF stéréo DSD64 de `blocks` blocs de 4096 octets par canal, octets tous différents d'un
/// voisin à l'autre (LSB en tête, comme le format).
fn dsf_file(blocks: usize) -> Vec<u8> {
    let data_len = blocks * 2 * 4096;
    let mut file = b"DSD ".to_vec();
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&((28 + 52 + 12 + data_len) as u64).to_le_bytes());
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
    for index in 0..data_len {
        file.push((index * 7 + index / 251) as u8);
    }
    file
}

fn from_bytes(bytes: &[u8]) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions::default()).unwrap()
}

#[test]
fn flac_ranges_join_bit_exact() {
    // 44,1 kHz : 588 échantillons par trame CUE ; 96 kHz : 1280.
    for (rate, bits) in [(44_100, 16), (96_000, 24)] {
        let frames = rate as usize * 3;
        let file = flac_file(&tone(frames, 2, bits), rate, bits);
        let open = || from_bytes(&file);
        let whole = collect(open().as_mut());
        let joined = joined(&open, &[0, 37, 150, 151]);
        assert_eq!(joined, whole, "{rate} Hz : plages bout à bout identiques au fichier");
    }
}

#[test]
fn dsf_ranges_join_byte_exact() {
    // DSD64 : 4704 octets par canal et par trame CUE, à cheval sur les blocs de 4096.
    let file = dsf_file(12);
    let open = || from_bytes(&file);
    let whole = collect(open().as_mut());
    let joined = joined(&open, &[0, 1, 4, 9]);
    assert_eq!(joined.dsd.len(), 2);
    assert_eq!(joined, whole, "octets DSD bout à bout identiques");
    // Une plage qui commence plus loin : premier octet à 4 × 4704.
    let mut decoder = RangeDecoder::new(open(), TrackRange::new(4, Some(5))).unwrap();
    let part = collect(&mut decoder);
    assert_eq!(part.dsd[1], whole.dsd[1][4 * 4704..5 * 4704]);
}

#[test]
fn seek_and_length_are_those_of_the_range() {
    let file = flac_file(&tone(44_100 * 3, 2, 16), 44_100, 16);
    let whole = collect(from_bytes(&file).as_mut());
    let mut decoder = RangeDecoder::new(from_bytes(&file), TrackRange::new(75, Some(150))).unwrap();
    assert_eq!(decoder.total_frames(), Some(44_100));
    assert_eq!(decoder.seek(1000).unwrap(), 1000);
    let after = collect(&mut decoder);
    assert_eq!(after.pcm[0], whole.pcm[0][44_100 + 1000..88_200], "déplacement compté depuis le début de la plage");
    // Au-delà de la fin : borné à la plage.
    assert_eq!(decoder.seek(1_000_000).unwrap(), 44_100);
    assert!(decoder.next_block().unwrap().is_none());
    // Dernière plage : jusqu'à la fin du fichier.
    let last = RangeDecoder::new(from_bytes(&file), TrackRange::new(150, None)).unwrap();
    assert_eq!(last.total_frames(), Some(44_100));
}

#[test]
fn range_past_the_end_is_refused() {
    let file = flac_file(&tone(44_100, 2, 16), 44_100, 16);
    let error = RangeDecoder::new(from_bytes(&file), TrackRange::new(75, None)).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn aac_ranges_join_without_gap() {
    let source = flac_file(&tone(48_000 * 3, 2, 16), 48_000, 16);
    let mut transcoder = Transcoder::new(from_bytes(&source), TranscodeOptions::new(TranscodeContainer::Aac)).unwrap();
    let mut file = Vec::new();
    transcoder.read_to_end(&mut file).unwrap();
    let open = || from_bytes(&file);
    let whole = collect(open().as_mut());
    let joined = joined(&open, &[0, 37, 150]);
    assert_eq!(joined.pcm[0].len(), whole.pcm[0].len(), "aucun échantillon perdu ni doublé");
    let difference = max_difference(&joined, &whole);
    assert!(difference < 1e-3, "raccord audible : écart {difference}");
}

/// Fichiers avec perte du corpus public (`tests/audio-corpus/fetch.ps1`), ignorés s'ils manquent.
#[test]
fn lossy_corpus_ranges_join_without_gap() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files");
    // Opus (SILK) : après le pré-roulage de 80 ms, le signal rejoint le décodage linéaire à
    // plus de 40 dB près, pas à l'identique.
    for (name, tolerance) in [
        ("taglib/tests/data/bladeenc.mp3", 1e-3),
        ("fate/mp3-conformance/compl.bit", 1e-3),
        ("mutagen/tests/data/example.opus", 1e-2),
        ("mutagen/tests/data/multipage-setup.ogg", 1e-3),
        ("taglib/tests/data/mac-399.ape", 0.0),
    ] {
        let Ok(file) = std::fs::read(root.join(name)) else { continue };
        let open = || from_bytes(&file);
        let whole = collect(open().as_mut());
        let length = whole.pcm.first().map_or(0, Vec::len) as u64;
        let frames = length * TrackRange::FRAMES_PER_SECOND / u64::from(open().spec().sample_rate);
        assert!(frames >= 6, "{name} : trop court pour être découpé");
        let cuts = [0, frames / 3, frames / 2];
        let joined = joined(&open, &cuts);
        assert_eq!(joined.pcm[0].len(), whole.pcm[0].len(), "{name} : aucun échantillon perdu ni doublé");
        let difference = max_difference(&joined, &whole);
        assert!(difference <= tolerance, "{name} : raccord audible, écart {difference}");
    }
}

#[cfg(feature = "serde")]
#[test]
fn track_ref_json_without_range_still_reads() {
    use crate::library::TrackRef;
    let track: TrackRef = serde_json::from_str(r#"{"path":"a.flac","track":{"area":"Whole","number":1}}"#).unwrap();
    assert_eq!(track, TrackRef::from("a.flac"));
    assert!(!serde_json::to_string(&track).unwrap().contains("range"), "pas de plage : champ absent");
    let ranged = TrackRef::with_range("a.flac", TrackRange::new(150, Some(375)));
    let back: TrackRef = serde_json::from_str(&serde_json::to_string(&ranged).unwrap()).unwrap();
    assert_eq!(back, ranged);
}
