use super::*;
use crate::decoder::flac::FlacDecoder;
use crate::decoder::md5::Md5;
use crate::decoder::AudioDecoder;
use std::io::Cursor;

/// Signal de test : sinus, bruit pseudo-aléatoire et transitoires, borné à `bits`.
fn signal(frames: usize, channels: usize, bits: u8, seed: u32) -> Vec<Vec<i32>> {
    let mut state = seed | 1;
    let amplitude = ((1i64 << (bits - 1)) - 1) as f64;
    (0..channels)
        .map(|channel| {
            (0..frames)
                .map(|index| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    let noise = (state as f64 / u32::MAX as f64 - 0.5) * 0.05;
                    let phase = index as f64 * (0.01 + channel as f64 * 0.003);
                    let burst = if index % 5000 < 3 { 0.9 } else { 0.0 };
                    let value = (0.6 * phase.sin() + noise + burst).clamp(-1.0, 1.0) * amplitude;
                    value.round() as i32
                })
                .collect()
        })
        .collect()
}

fn encode(planes: &[Vec<i32>], sample_rate: u32, bits: u8, chunk: usize) -> Vec<u8> {
    let mut settings = FlacEncoderSettings::new(sample_rate, planes.len() as u16, bits);
    settings.total_frames = Some(planes[0].len() as u64);
    let mut encoder = FlacEncoder::new(settings).unwrap();
    let mut output = encoder.header();
    // Alimentation par morceaux irréguliers, comme depuis un décodeur.
    let mut offset = 0;
    while offset < planes[0].len() {
        let end = (offset + chunk).min(planes[0].len());
        let slices: Vec<&[i32]> = planes.iter().map(|plane| &plane[offset..end]).collect();
        encoder.write(&slices, &mut output).unwrap();
        offset = end;
    }
    encoder.finish(&mut output);
    let info = encoder.finished_stream_info();
    output[8..42].copy_from_slice(&info);
    output
}

fn decode(bytes: Vec<u8>) -> (Vec<Vec<i32>>, [u8; 16]) {
    let mut decoder = FlacDecoder::from_source(Box::new(Cursor::new(bytes))).unwrap();
    let expected_md5 = decoder.stream_info().md5;
    let channels = usize::from(decoder.spec().channels);
    let mut planes = vec![Vec::new(); channels];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    (planes, expected_md5)
}

fn md5_of(planes: &[Vec<i32>], bits: u8) -> [u8; 16] {
    let width = usize::from(bits).div_ceil(8);
    let mut md5 = Md5::new();
    let mut bytes = Vec::new();
    for frame in 0..planes[0].len() {
        for plane in planes {
            bytes.extend_from_slice(&plane[frame].to_le_bytes()[..width]);
        }
    }
    md5.update(&bytes);
    md5.finish()
}

fn round_trip(planes: Vec<Vec<i32>>, sample_rate: u32, bits: u8) -> usize {
    let bytes = encode(&planes, sample_rate, bits, 1000);
    let size = bytes.len();
    let (decoded, md5) = decode(bytes.clone());
    assert_eq!(decoded, planes, "{bits} bits, {} canaux", planes.len());
    assert_eq!(md5, md5_of(&planes, bits));
    #[cfg(feature = "compare-symphonia")]
    symphonia_agrees(bytes, &planes, bits);
    size
}

#[cfg(feature = "compare-symphonia")]
fn symphonia_agrees(bytes: Vec<u8>, planes: &[Vec<i32>], bits: u8) {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    // Symphonia rend des entiers alignés à gauche sur 32 bits, et se trompe à 32 bits stéréo.
    if bits == 32 {
        return;
    }
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Default::default(), source, FormatOptions::default(), Default::default())
        .unwrap();
    let track = format.default_track(TrackType::Audio).unwrap();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(track.codec_params.as_ref().unwrap().audio().unwrap(), &AudioDecoderOptions::default())
        .unwrap();
    let mut samples: Vec<i32> = Vec::new();
    let mut buffer: Vec<i32> = Vec::new();
    while let Ok(Some(packet)) = format.next_packet() {
        decoder.decode(&packet).unwrap().copy_to_vec_interleaved(&mut buffer);
        samples.extend_from_slice(&buffer);
    }
    let shift = 32 - u32::from(bits);
    let expected: Vec<i32> = (0..planes[0].len())
        .flat_map(|frame| planes.iter().map(move |plane| plane[frame] << shift))
        .collect();
    assert_eq!(samples, expected, "Symphonia, {bits} bits");
}

#[test]
fn round_trips_common_formats_bit_perfectly() {
    let size = round_trip(signal(44_100, 2, 16, 7), 44_100, 16);
    // Le bruit à -26 dB limite le gain (environ 11 bits utiles sur 16) : rester sous 80 %.
    assert!(size < 44_100 * 2 * 2 * 8 / 10, "taille {size}");
    round_trip(signal(30_000, 2, 24, 11), 96_000, 24);
    round_trip(signal(9_000, 6, 24, 13), 48_000, 24);
    round_trip(signal(5_000, 1, 8, 17), 22_050, 8);
    round_trip(signal(7_000, 3, 20, 19), 192_000, 20);
}

#[test]
fn round_trips_edge_cases() {
    // 32 bits stéréo : canal side sur 33 bits.
    round_trip(signal(6_000, 2, 32, 23), 44_100, 32);
    // Fréquence non standard, profondeur 12 bits, dernier bloc très court.
    round_trip(signal(4_097, 2, 12, 29), 37_800, 12);
    // Silence, constante et bits inutilisés (24 bits contenant du 16 bits).
    round_trip(vec![vec![0; 10_000], vec![1234; 10_000]], 48_000, 16);
    let padded: Vec<Vec<i32>> = signal(10_000, 2, 16, 31)
        .into_iter()
        .map(|plane| plane.into_iter().map(|value| value << 8).collect())
        .collect();
    round_trip(padded, 48_000, 24);
    // Extrêmes et bruit blanc plein échelle (incompressible : repli verbatim).
    let mut state = 99u32;
    let noise: Vec<i32> = (0..8_192)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as i16 as i32
        })
        .collect();
    let extremes: Vec<i32> = (0..8_192).map(|index| if index % 2 == 0 { 32767 } else { -32768 }).collect();
    round_trip(vec![noise, extremes], 44_100, 16);
}
