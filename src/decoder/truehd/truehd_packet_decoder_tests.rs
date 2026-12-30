use super::*;
use crate::decoder::{AudioDecoder, DecoderOptions, open_audio_decoder_from};
use crate::metadata::read_metadata_from;
use crate::source::codec::AudioCodec;
use crate::source::format::matroska::matroska_test_file::{audio_track, cluster, file, simple_block};
use std::io::Cursor;

/// 5.1 à 48 kHz, 1 290 échantillons en 33 unités.
const SURROUND: &[u8] = include_bytes!("truehd_fixture_51.thd");
/// Stéréo à 96 kHz, 2 560 échantillons en 32 unités.
const STEREO: &[u8] = include_bytes!("truehd_fixture_stereo.mlp");

fn units(stream: &[u8]) -> Vec<&[u8]> {
    Units::new(stream).map(Result::unwrap).collect()
}

/// Un cluster par groupe de douze unités (10 ms), chaque bloc daté à la milliseconde.
fn matroska(codec: &str, rate: f64, channels: u64, units: &[Vec<u8>]) -> Vec<u8> {
    let clusters: Vec<_> = units
        .chunks(12)
        .enumerate()
        .map(|(index, units)| {
            let blocks: Vec<_> = units.iter().enumerate().map(|(unit, data)| simple_block((unit as f64 / 1.2).round() as i16, data)).collect();
            cluster(index as u64 * 10, &blocks)
        })
        .collect();
    file("matroska", &[audio_track(codec, &[], rate, channels, 0, &[])], None, &clusters)
}

fn open(bytes: Vec<u8>) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap()
}

fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<Vec<i32>> {
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    planes
}

/// Ce que rend le décodeur de flux, sans conteneur.
fn reference(stream: &[u8], presentation: Presentation) -> Vec<Vec<i32>> {
    let mut decoder = Decoder::new(presentation);
    decoder.push(stream).unwrap().unwrap();
    decoder.planes().to_vec()
}

fn owned(stream: &[u8]) -> Vec<Vec<u8>> {
    units(stream).into_iter().map(<[u8]>::to_vec).collect()
}

#[test]
fn a_matroska_track_is_probed_and_decoded_losslessly() {
    for (stream, id, codec, rate, channels) in [(SURROUND, "A_TRUEHD", AudioCodec::TrueHd, 48_000, 6), (STEREO, "A_MLP", AudioCodec::Mlp, 96_000, 2)] {
        let bytes = matroska(id, f64::from(rate), channels, &owned(stream));
        let properties = read_metadata_from(Box::new(Cursor::new(bytes.clone()))).unwrap().properties;
        assert_eq!((properties.codec, properties.sample_rate, properties.channels), (codec, rate, channels as u16));
        assert_eq!(properties.bits_per_sample(), Some(24));
        let mut decoder = open(bytes);
        assert_eq!(decoder.spec(), AudioSpec { sample_rate: rate, channels: channels as u16, format: SampleFormat::Int { bits: 24 } });
        assert_eq!(decode_all(decoder.as_mut()), reference(stream, Presentation::Full));
    }
}

#[test]
fn the_stereo_mix_of_the_stream_can_be_selected() {
    let bytes = matroska("A_TRUEHD", 48_000.0, 6, &owned(SURROUND));
    let mut decoder = open(bytes);
    assert!(decoder.select_stereo());
    assert_eq!(decoder.spec().channels, 2);
    assert_eq!(decode_all(decoder.as_mut()), reference(SURROUND, Presentation::Stereo));
    decoder.seek(0).unwrap();
    assert_eq!(decode_all(decoder.as_mut()), reference(SURROUND, Presentation::Stereo));
    // Déjà en stéréo : rien à choisir.
    assert!(!decoder.select_stereo());
    let mut stereo = open(matroska("A_MLP", 96_000.0, 2, &owned(STEREO)));
    assert!(!stereo.select_stereo());
    assert_eq!(decode_all(stereo.as_mut()), reference(STEREO, Presentation::Full));
}

#[test]
fn a_damaged_packet_is_silent_until_the_next_major_sync() {
    let expected = reference(SURROUND, Presentation::Full);
    let mut damaged = owned(SURROUND);
    let last = damaged[5].len() - 1;
    damaged[5][last] ^= 1;
    let majors: Vec<usize> = (0..damaged.len()).filter(|&index| super::super::truehd_units::is_major_unit(&damaged[index])).collect();
    let resume = majors.into_iter().find(|&index| index > 5).unwrap() * 40;
    let mut decoder = open(matroska("A_TRUEHD", 48_000.0, 6, &damaged));
    for (plane, expected) in decode_all(decoder.as_mut()).iter().zip(&expected) {
        assert_eq!(plane.len(), expected.len(), "durée conservée");
        assert_eq!(plane[..200], expected[..200]);
        assert!(plane[200..resume].iter().all(|&sample| sample == 0));
        assert_eq!(plane[resume..], expected[resume..]);
    }
}

#[test]
fn a_stream_cut_before_its_first_major_sync_keeps_its_duration() {
    let expected = reference(SURROUND, Presentation::Full);
    let cut = owned(SURROUND).split_off(1);
    let mut decoder = open(matroska("A_TRUEHD", 48_000.0, 6, &cut));
    let planes = decode_all(decoder.as_mut());
    assert_eq!(planes[0].len(), expected[0].len() - 40);
    assert_eq!(planes[0].last(), expected[0].last());

    // Aucune synchronisation : refusé.
    let minor = vec![cut[0].clone(); 3];
    assert!(open_audio_decoder_from(Box::new(Cursor::new(matroska("A_TRUEHD", 48_000.0, 6, &minor))), DecoderOptions::default()).is_err());
}

#[test]
fn seeking_resumes_on_a_major_sync_before_the_target() {
    // Douze fois le même flux : 396 unités, plus que l'intervalle de synchronisation. La
    // dernière unité, plus courte, est retirée pour garder 40 échantillons par unité.
    let mut once = owned(SURROUND);
    once.pop();
    let units: Vec<_> = once.iter().cycle().take(once.len() * 12).cloned().collect();
    let bytes = matroska("A_TRUEHD", 48_000.0, 6, &units);
    let all = decode_all(open(bytes.clone()).as_mut());
    let mut decoder = open(bytes);
    for target in [0, 12_000, 7_777, 480] {
        assert_eq!(decoder.seek(target).unwrap(), target);
        // Les clusters tombent juste à la milliseconde : la reprise est exacte.
        for (plane, all) in decode_all(decoder.as_mut()).iter().zip(&all) {
            assert!(plane[..] == all[target as usize..], "position {target}");
        }
    }
}
