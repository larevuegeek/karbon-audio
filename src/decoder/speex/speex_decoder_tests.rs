use super::speex_bits::SpeexBits;
use crate::analyser::read_audio_analysis_from;
use crate::decoder::md5::Md5;
use crate::decoder::{AudioDecoder, AudioPlanes, DecoderOptions, SampleFormat, open_audio_decoder_from};
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

/// Encodés par libspeex au travers de FFmpeg (signal synthétique de 2,4 s) : bande étroite
/// VBR avec détection d'activité et transmission discontinue (silence au milieu), large bande
/// stéréo à trois trames par paquet, ultra-large VBR à deux trames par paquet.
const NARROWBAND_DTX: &[u8] = include_bytes!("speex_fixture_nb_dtx.spx");
const WIDEBAND_STEREO: &[u8] = include_bytes!("speex_fixture_wb_stereo.spx");
const ULTRA_WIDEBAND: &[u8] = include_bytes!("speex_fixture_uwb.spx");

/// Fixture, canaux, fréquence, échantillons sans rognage, MD5 de la sortie 16 bits de
/// libspeex (`ffmpeg -c:a libspeex -i … -f md5 -`), dernière position granulaire.
type Fixture = (&'static [u8], u16, u32, u64, &'static str, u64);

const FIXTURES: [Fixture; 3] = [
    (NARROWBAND_DTX, 1, 8000, 19_200, "490d3db79987ab156078b972a24b363d", 19_160),
    (WIDEBAND_STEREO, 2, 16_000, 38_400, "cbde76fd62a3091b4d9f6e3ac0b2d1ee", 38_257),
    (ULTRA_WIDEBAND, 1, 32_000, 76_800, "421ecd4410e8ced4a07d6f06a8494bc3", 76_451),
];

fn open(bytes: &[u8], gapless: bool) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions { gapless }).unwrap()
}

/// Échantillons entrelacés.
fn collect(decoder: &mut dyn AudioDecoder) -> Vec<i16> {
    let mut samples = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        let AudioPlanes::Int(planes) = block.planes else { panic!("sortie entière attendue") };
        for frame in 0..block.frames {
            for plane in planes {
                samples.push(plane[frame] as i16);
            }
        }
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
fn decodes_like_libspeex() {
    for (bytes, channels, rate, frames, md5, _) in FIXTURES {
        let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!((analysis.format, analysis.codec), (AudioFormatResult::Detected(AudioFileFormat::Ogg), AudioCodec::Speex));
        let mut decoder = open(bytes, false);
        let spec = decoder.spec();
        assert_eq!((spec.channels, spec.sample_rate, spec.format), (channels, rate, SampleFormat::Int { bits: 16 }));
        let samples = collect(decoder.as_mut());
        assert_eq!(samples.len() as u64, frames * u64::from(channels));
        assert_eq!(md5_hex(&samples), md5, "{rate} Hz, {channels} canaux");
    }
}

/// Rognage : délai de l'encodeur (positions granulaires) puis délai du décodeur, 40
/// échantillons par bande, comme speexdec ; la fin s'arrête à la dernière position.
#[test]
fn gapless_trims_both_delays() {
    for (bytes, channels, _, _, _, granule) in FIXTURES {
        let raw = collect(open(bytes, false).as_mut());
        let mut decoder = open(bytes, true);
        let lookahead = match decoder.spec().sample_rate {
            8000 => 40,
            16_000 => 80,
            _ => 160,
        };
        assert_eq!(decoder.total_frames(), Some(granule - lookahead));
        let trimmed = collect(decoder.as_mut());
        let channels = usize::from(channels);
        assert_eq!(trimmed.len(), (granule - lookahead) as usize * channels);
        // Le premier paquet est daté avant zéro du délai de l'encodeur.
        let raw_frames = raw.len() / channels;
        let encoder_delay = raw_frames - granule as usize;
        let start = (encoder_delay + lookahead as usize) * channels;
        assert_eq!(trimmed[..], raw[start..start + trimmed.len()]);
    }
}

/// Déplacements : la suite rejoint le décodage linéaire après le pré-roulage (bruit
/// pseudo-aléatoire des trames de silence mis à part, d'où une tolérance).
#[test]
fn seeks_converge_on_linear_decoding() {
    for (bytes, channels, _, _, _, _) in FIXTURES {
        let mut decoder = open(bytes, true);
        let channels = usize::from(channels);
        let linear = collect(decoder.as_mut());
        let frames = (linear.len() / channels) as u64;
        for target in [0, 1, 159, 5000, frames / 2, frames - 7, frames / 3, frames, frames + 5] {
            let position = decoder.seek(target).unwrap();
            assert_eq!(position, target.min(frames));
            let rest = collect(decoder.as_mut());
            let start = position as usize * channels;
            assert_eq!(rest.len(), linear.len() - start, "déplacement à {target}");
            let (mut signal, mut error) = (0f64, 0f64);
            for (&ours, &reference) in rest.iter().zip(&linear[start..]) {
                signal += f64::from(reference).powi(2);
                error += (f64::from(ours) - f64::from(reference)).powi(2);
            }
            assert!(error == 0.0 || 10.0 * (signal / error).log10() > 40.0, "déplacement à {target} : SNR {}", 10.0 * (signal / error).log10());
        }
    }
}

#[test]
fn bit_reader_overflow_is_sticky() {
    let mut bits = SpeexBits::new(&[0b1010_0000]);
    assert_eq!(bits.unpack(3), 0b101);
    assert_eq!(bits.remaining(), 5);
    assert_eq!(bits.unpack(6), 0);
    assert_eq!(bits.remaining(), -1);
    assert_eq!(bits.unpack(1), 0);
    assert_eq!(bits.peek(), 0);
}

#[test]
fn lists_a_single_track() {
    let tracks = crate::decoder::list_audio_tracks_from(Box::new(Cursor::new(ULTRA_WIDEBAND.to_vec()))).unwrap();
    assert_eq!(tracks.len(), 1);
    let track = tracks[0];
    assert_eq!((track.id, track.id.to_string(), track.channels, track.frames), (crate::decoder::TrackId::WHOLE, "1".to_string(), 1, Some(76_291)));
}
