use super::amr_nb_decoder::amr_nb_frame_bytes;
use super::amr_wb_decoder::{amr_wb_frame_bytes, AmrWbDecoder};
use super::amr_wb_tables::{DFH_M7K, SORT_660};
use crate::analyser::read_audio_analysis_from;
use crate::decoder::md5::Md5;
use crate::decoder::{AudioDecoder, AudioPlanes, DecoderOptions, SampleFormat, open_audio_decoder_from};
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

/// Encodés au travers de FFmpeg (signal synthétique de 2,4 s, silence au milieu) : AMR-NB
/// 7,95 kbit/s avec transmission discontinue (opencore), AMR-WB 23,85 kbit/s avec
/// transmission discontinue et AMR-WB 6,6 kbit/s en 3GP (vo-amrwbenc).
const NB_DTX: &[u8] = include_bytes!("amr_fixture_nb_dtx.amr");
const WB_DTX: &[u8] = include_bytes!("amr_fixture_wb_dtx.awb");
const WB_3GP: &[u8] = include_bytes!("amr_fixture_wb_6k60.3gp");

/// Fixture, format, codec, fréquence, échantillons, MD5 de la sortie 16 bits d'opencore-amr
/// (`ffmpeg -c:a libopencore_amrnb|wb -i … -f md5 -`).
type Fixture = (&'static [u8], AudioFileFormat, AudioCodec, u32, usize, &'static str);

const FIXTURES: [Fixture; 3] = [
    (NB_DTX, AudioFileFormat::Amr, AudioCodec::AmrNb, 8000, 19_360, "b2f08c22a09aa00eb9ae4c0d91ca371f"),
    (WB_DTX, AudioFileFormat::Amr, AudioCodec::AmrWb, 16_000, 38_400, "b8fe5ebe39af134a5131e7f725969507"),
    (WB_3GP, AudioFileFormat::Mpeg4, AudioCodec::AmrWb, 16_000, 38_320, "9527eda8bd1e8bdb6a8bcd59e04cfdf3"),
];

fn open(bytes: &[u8]) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions::default()).unwrap()
}

fn collect(decoder: &mut dyn AudioDecoder) -> Vec<i16> {
    let mut samples = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        let AudioPlanes::Int(planes) = block.planes else { panic!("sortie entière attendue") };
        samples.extend(planes[0][..block.frames].iter().map(|&sample| sample as i16));
    }
    samples
}

fn md5_hex(samples: &[i16]) -> String {
    let mut md5 = Md5::new();
    for sample in samples {
        md5.update(&sample.to_le_bytes());
    }
    md5.finish().iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn decodes_like_opencore() {
    for (bytes, format, codec, rate, frames, md5) in FIXTURES {
        let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        // MPEG-4 reste un candidat (famille ISO BMFF), confirmé par la piste.
        let detected = match analysis.format {
            AudioFormatResult::Detected(found) | AudioFormatResult::Candidate(found) => found,
            _ => AudioFileFormat::Unknown,
        };
        assert_eq!((detected, analysis.codec), (format, codec));
        let mut decoder = open(bytes);
        let spec = decoder.spec();
        assert_eq!((spec.channels, spec.sample_rate, spec.format), (1, rate, SampleFormat::Int { bits: 16 }));
        let samples = collect(decoder.as_mut());
        assert_eq!(samples.len(), frames);
        assert_eq!(md5_hex(&samples), md5, "{codec:?}");
    }
}

/// Déplacements : position exacte ; la suite rejoint le décodage linéaire après les 2 s de
/// pré-roulage (au début du fichier, décodage identique).
#[test]
fn seeks_with_pre_roll() {
    for (bytes, format, _, _, _, _) in FIXTURES {
        if format != AudioFileFormat::Amr {
            continue;
        }
        let mut decoder = open(bytes);
        let linear = collect(decoder.as_mut());
        let total = linear.len() as u64;
        assert_eq!(decoder.total_frames(), Some(total));
        for target in [0, 1, 159, 7000, total / 2, total - 3, total, total + 9] {
            let position = decoder.seek(target).unwrap();
            assert_eq!(position, target.min(total));
            let rest = collect(decoder.as_mut());
            let start = position as usize;
            assert_eq!(rest.len(), linear.len() - start, "déplacement à {target}");
            let (mut signal, mut error) = (0f64, 0f64);
            for (&ours, &reference) in rest.iter().zip(&linear[start..]) {
                signal += f64::from(reference).powi(2);
                error += (f64::from(ours) - f64::from(reference)).powi(2);
            }
            assert!(error == 0.0 || 10.0 * (signal / error).log10() > 30.0, "déplacement à {target}");
        }
    }
}

#[test]
fn frame_sizes_follow_rfc_4867() {
    let nb: Vec<usize> = (0..16).map(amr_nb_frame_bytes).collect();
    assert_eq!(nb, [12, 13, 15, 17, 19, 20, 26, 31, 5, 0, 0, 0, 0, 0, 0, 0]);
    let wb: Vec<usize> = (0..16).map(amr_wb_frame_bytes).collect();
    assert_eq!(wb, [17, 23, 32, 36, 40, 46, 50, 58, 60, 5, 0, 0, 0, 0, 0, 0]);
}

/// Trame de réinitialisation AMR-WB à 6,6 kbit/s en tête : décodeur au repos, sortie au
/// motif de réinitialisation (8).
#[test]
fn wideband_homing_frame_outputs_the_homing_pattern() {
    // Bits de la trame de référence dans l'ordre des paramètres (15 bits par mot), puis
    // dans l'ordre de transmission.
    let mut serial = [0u8; 132];
    for (index, bit) in serial.iter_mut().enumerate() {
        let (word, offset) = (index / 15, index % 15);
        let value = if word < 8 { DFH_M7K[word] } else { DFH_M7K[8] >> 3 };
        let width = if word < 8 { 15 } else { 12 };
        *bit = ((value >> (width - 1 - offset)) & 1) as u8;
    }
    let mut data = [0u8; 17];
    for (index, &position) in SORT_660.iter().enumerate() {
        data[index >> 3] |= serial[position as usize] << (7 - (index & 7));
    }
    let mut decoder = AmrWbDecoder::default();
    let mut out = [0i16; 320];
    decoder.decode_frame(0, &data, &mut out);
    assert!(out.iter().all(|&sample| sample == 8));
}
