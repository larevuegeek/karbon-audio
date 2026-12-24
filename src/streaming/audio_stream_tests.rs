use super::*;
use crate::decoder::{DecoderOptions, SampleFormat, TrackId, TrackRange, open_audio_decoder, open_audio_decoder_from};
use crate::encoder::{WavSampleFormat, wav_header, write_wav_int};
use crate::library::TrackRef;
use crate::transcoder::{TranscodeContainer, TranscodeOptions, transcode_file};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("karbon-stream-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// WAVE stéréo entier.
fn wav(path: &Path, rate: u32, bits: u8, frames: usize) -> Vec<Vec<i32>> {
    let range = 1i64 << (bits - 2);
    let planes: Vec<Vec<i32>> = (0..2).map(|channel| (0..frames).map(|index| (((index as i64 * 7919 + channel * 104_729) % (2 * range)) - range) as i32).collect()).collect();
    let slices: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
    let mut data = Vec::new();
    write_wav_int(&slices, bits, &mut data);
    let mut file = wav_header(rate, 2, WavSampleFormat::Int { bits }, Some(data.len() as u64));
    file.extend(data);
    std::fs::write(path, file).unwrap();
    planes
}

fn read_all(mut stream: AudioStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    bytes
}

/// Flux transcodé décodé : forme du signal et échantillons entiers.
fn decode(bytes: Vec<u8>) -> (crate::decoder::AudioSpec, Vec<Vec<i32>>) {
    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    let spec = decoder.spec();
    let mut planes = vec![Vec::new(); usize::from(spec.channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    (spec, planes)
}

#[test]
fn browser_formats_are_served_as_is() {
    let directory = TempDir::new("original");
    let source = directory.0.join("a.wav");
    wav(&source, 44_100, 16, 10_000);
    let flac = directory.0.join("a.flac");
    transcode_file(&source, &flac, TranscodeOptions::new(TranscodeContainer::Flac)).unwrap();
    for (path, mime) in [(&source, "audio/wav"), (&flac, "audio/flac")] {
        let stream = open_stream(path, &StreamOptions::default()).unwrap();
        assert!(!stream.is_transcoded());
        assert_eq!(stream.mime_type(), mime);
        let size = std::fs::metadata(path).unwrap().len();
        assert_eq!(stream.content_length(), Some(size));
        assert_eq!(stream.duration_seconds(), Some(10_000.0 / 44_100.0));
        assert_eq!(read_all(stream), std::fs::read(path).unwrap());
    }

    // Requête Range : à partir d'un octet.
    let mut stream = open_stream(&flac, &StreamOptions::default()).unwrap();
    stream.seek_bytes(100).unwrap();
    let mut tail = Vec::new();
    stream.take(50).read_to_end(&mut tail).unwrap();
    assert_eq!(tail, std::fs::read(&flac).unwrap()[100..150]);
}

#[test]
fn limits_force_transcoding_within_the_rate_family() {
    let directory = TempDir::new("limits");
    let path = directory.0.join("hd.wav");
    let source = wav(&path, 96_000, 24, 9_600);

    let options = StreamOptions { max_sample_rate: Some(48_000), ..StreamOptions::default() };
    let mut stream = open_stream(&path, &options).unwrap();
    assert!(stream.is_transcoded());
    assert_eq!((stream.mime_type(), stream.content_length()), ("audio/flac", None));
    assert_eq!((stream.spec().sample_rate, stream.spec().format), (48_000, SampleFormat::Int { bits: 24 }));
    assert!(stream.seek_bytes(0).is_err());
    let (spec, planes) = decode(read_all(stream));
    assert_eq!(spec.sample_rate, 48_000);
    assert!((planes[0].len() as i64 - 4_800).abs() < 64, "{} trames", planes[0].len());

    // 24 bits sous une limite de 16 : même fréquence, profondeur réduite.
    let options = StreamOptions { max_bits: Some(16), ..StreamOptions::default() };
    let (spec, planes) = decode(read_all(open_stream(&path, &options).unwrap()));
    assert_eq!((spec.sample_rate, spec.format), (96_000, SampleFormat::Int { bits: 16 }));
    assert_eq!(planes[0].len(), source[0].len());

    // Format imposé : WAVE, échantillons intacts.
    let options = StreamOptions { format: StreamFormat::Wav, ..StreamOptions::default() };
    let stream = open_stream(&path, &options).unwrap();
    assert_eq!(stream.mime_type(), "audio/wav");
    assert_eq!(decode(read_all(stream)).1, source);
}

#[test]
fn start_position_transcodes_from_there() {
    let directory = TempDir::new("start");
    let path = directory.0.join("a.wav");
    let source = wav(&path, 44_100, 16, 44_100);
    let options = StreamOptions { start_seconds: 0.5, ..StreamOptions::default() };
    let stream = open_stream(&path, &options).unwrap();
    assert!(stream.is_transcoded());
    assert_eq!(stream.duration_seconds(), Some(0.5));
    let bytes = read_all(stream);
    // En-tête FLAC : durée comptée depuis le départ.
    assert_eq!(open_audio_decoder_from(Box::new(Cursor::new(bytes.clone())), DecoderOptions::default()).unwrap().total_frames(), Some(22_050));
    let (_, planes) = decode(bytes);
    assert_eq!(planes[0], source[0][22_050..]);
    assert_eq!(planes[1], source[1][22_050..]);
}

#[test]
fn sacd_tracks_are_transcoded() {
    use crate::decoder::dst::dst_test_encoder::dst_test_signal;
    use crate::decoder::sacd::tests::{FRAME_BYTES, disc_image};
    let directory = TempDir::new("sacd");
    let path = directory.0.join("disque.iso");
    std::fs::write(&path, disc_image(&[(&dst_test_signal(2, 6 * FRAME_BYTES, 2), false)])).unwrap();
    let track = TrackRef::new(&path, "stereo/2".parse().unwrap());
    let original = StreamOptions { format: StreamFormat::Original, ..StreamOptions::default() };
    assert_eq!(open_stream(track.clone(), &original).err().map(|error| error.kind()), Some(io::ErrorKind::InvalidInput));

    let stream = open_stream(track, &StreamOptions::default()).unwrap();
    assert_eq!((stream.mime_type(), stream.spec().sample_rate), ("audio/flac", 88_200));
    assert_eq!(stream.duration_seconds(), Some(3.0 / 75.0));
    let (spec, planes) = decode(read_all(stream));
    assert_eq!((spec.sample_rate, spec.format), (88_200, SampleFormat::Int { bits: 24 }));
    // 3 trames SACD de 1/75 s à 88,2 kHz.
    assert!((planes[0].len() as i64 - 3_528).abs() < 64, "{} trames", planes[0].len());

    // Image entière servie telle quelle si on la demande.
    let stream = open_stream(TrackRef::new(&path, TrackId::WHOLE), &original).unwrap();
    assert_eq!(stream.mime_type(), "application/x-iso9660-image");
    let _ = open_audio_decoder(&path, DecoderOptions::default()).unwrap();
}

#[test]
fn cue_ranges_are_transcoded_alone() {
    let directory = TempDir::new("cue");
    let path = directory.0.join("album.wav");
    let source = wav(&path, 44_100, 16, 44_100 * 2);
    // Trames 75 à 120 : de 1 s à 1,6 s.
    let track = TrackRef::with_range(&path, TrackRange::new(75, Some(120)));
    let original = StreamOptions { format: StreamFormat::Original, ..StreamOptions::default() };
    assert_eq!(open_stream(track.clone(), &original).err().map(|error| error.kind()), Some(io::ErrorKind::InvalidInput));

    let stream = open_stream(track.clone(), &StreamOptions::default()).unwrap();
    assert!(stream.is_transcoded(), "jamais le fichier entier");
    assert_eq!(stream.duration_seconds(), Some(0.6));
    let (_, planes) = decode(read_all(stream));
    assert_eq!(planes[0], source[0][44_100..70_560]);
    assert_eq!(planes[1], source[1][44_100..70_560]);

    // Départ en cours de piste : compté depuis le début de la plage.
    let options = StreamOptions { start_seconds: 0.5, ..StreamOptions::default() };
    let (_, planes) = decode(read_all(open_stream(track, &options).unwrap()));
    assert_eq!(planes[0], source[0][66_150..70_560]);
}

#[test]
fn equalizer_forces_an_equalized_transcode() {
    use crate::dsp::{EqBand, Equalizer, EqualizerSettings};
    let directory = TempDir::new("eq");
    let path = directory.0.join("a.wav");
    let source = wav(&path, 48_000, 24, 9_600);

    // Réglages neutres : fichier servi tel quel.
    let neutral = StreamOptions { equalizer: Some(EqualizerSettings::default()), ..StreamOptions::default() };
    assert!(!open_stream(&path, &neutral).unwrap().is_transcoded());

    let settings = EqualizerSettings::new(vec![EqBand::peak(3_000.0, 4.0, 1.5), EqBand::low_shelf(100.0, -3.0, 0.7)]);
    let options = StreamOptions { equalizer: Some(settings.clone()), ..StreamOptions::default() };
    let stream = open_stream(&path, &options).unwrap();
    assert!(stream.is_transcoded());
    assert_eq!((stream.mime_type(), stream.spec().format), ("audio/flac", SampleFormat::Int { bits: 24 }));
    let (spec, planes) = decode(read_all(stream));
    assert_eq!(spec.sample_rate, 48_000);
    let mut equalizer = Equalizer::new(&settings, 48_000, 2);
    for (channel, plane) in planes.iter().enumerate() {
        let mut expected: Vec<f32> = source[channel].iter().map(|&sample| sample as f32 / 8_388_608.0).collect();
        equalizer.process(channel, &mut expected);
        assert_eq!(plane.len(), expected.len());
        // Dither TPDF du passage en 24 bits : 2 LSB au plus.
        for (index, (&sample, &wanted)) in plane.iter().zip(&expected).enumerate() {
            let error = (f64::from(sample) - f64::from(wanted) * 8_388_608.0).abs();
            assert!(error <= 2.0, "canal {channel}, trame {index} : écart de {error} LSB");
        }
    }

    // Réglages invalides : refusés.
    let invalid = StreamOptions { equalizer: Some(EqualizerSettings::new(vec![EqBand::peak(0.0, 3.0, 1.0)])), ..StreamOptions::default() };
    assert_eq!(open_stream(&path, &invalid).err().map(|error| error.kind()), Some(io::ErrorKind::InvalidInput));
}

#[test]
fn equalized_sacd_track_is_converted_first() {
    use crate::decoder::dst::dst_test_encoder::dst_test_signal;
    use crate::decoder::sacd::tests::{FRAME_BYTES, disc_image};
    use crate::dsp::{EqPreset, EqualizerSettings};
    let directory = TempDir::new("eq-sacd");
    let path = directory.0.join("disque.iso");
    std::fs::write(&path, disc_image(&[(&dst_test_signal(2, 6 * FRAME_BYTES, 2), false)])).unwrap();
    let options = StreamOptions { equalizer: Some(EqualizerSettings::preset(EqPreset::Rock)), max_sample_rate: Some(48_000), ..StreamOptions::default() };
    let stream = open_stream(TrackRef::new(&path, "stereo/1".parse().unwrap()), &options).unwrap();
    assert_eq!((stream.spec().sample_rate, stream.duration_seconds()), (44_100, Some(3.0 / 75.0)));
    let (spec, planes) = decode(read_all(stream));
    assert_eq!(spec.sample_rate, 44_100);
    assert!((planes[0].len() as i64 - 1_764).abs() < 64, "{} trames", planes[0].len());
}

#[test]
fn aac_streams_are_lossy_stereo_at_the_requested_bitrate() {
    let directory = TempDir::new("aac");
    let path = directory.0.join("a.wav");
    wav(&path, 96_000, 24, 96_000 * 3);
    let options = StreamOptions { format: StreamFormat::Aac, bitrate: Some(128_000), ..StreamOptions::default() };
    let stream = open_stream(&path, &options).unwrap();
    assert!(stream.is_transcoded());
    assert_eq!(stream.mime_type(), "audio/aac");
    assert_eq!((stream.spec().sample_rate, stream.spec().channels), (48_000, 2));
    let bytes = read_all(stream);
    let kbps = bytes.len() as f64 * 8.0 / 3.0 / 1000.0;
    assert!((100.0..150.0).contains(&kbps), "{kbps:.0} kbit/s");

    let mut decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).unwrap();
    assert_eq!((decoder.spec().sample_rate, decoder.spec().channels), (48_000, 2));
    let mut frames = 0;
    while let Some(block) = decoder.next_block().unwrap() {
        frames += block.frames;
    }
    // Trois secondes, plus le délai de l'encodeur et la dernière trame complétée.
    assert!((48_000 * 3..48_000 * 3 + 3 * 1024).contains(&frames), "{frames}");
}

#[test]
fn aac_keeps_aac_rates_and_lowers_the_others() {
    use super::audio_stream::aac_rate;
    use crate::decoder::AudioSpec;
    let pcm = |rate| AudioSpec { sample_rate: rate, channels: 2, format: SampleFormat::Int { bits: 24 } };
    assert_eq!(aac_rate(pcm(44_100), None), None);
    assert_eq!(aac_rate(pcm(96_000), None), Some(48_000));
    assert_eq!(aac_rate(pcm(176_400), None), Some(44_100));
    assert_eq!(aac_rate(pcm(37_800), None), Some(48_000));
    assert_eq!(aac_rate(pcm(44_100), Some(22_050)), Some(22_050));
    let dsd = AudioSpec { sample_rate: 2_822_400, channels: 2, format: SampleFormat::Dsd };
    assert_eq!(aac_rate(dsd, None), Some(44_100));
}

#[test]
fn aac_folds_multichannel_down_to_stereo() {
    let directory = TempDir::new("aac51");
    let path = directory.0.join("a.wav");
    let planes: Vec<Vec<i32>> = (0..6).map(|channel| (0..48_000).map(|n| ((n * (channel + 3) * 37) % 20_000) - 10_000).collect()).collect();
    let slices: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
    let mut data = Vec::new();
    write_wav_int(&slices, 16, &mut data);
    let mut file = wav_header(48_000, 6, WavSampleFormat::Int { bits: 16 }, Some(data.len() as u64));
    file.extend(data);
    std::fs::write(&path, file).unwrap();

    let options = StreamOptions { format: StreamFormat::Aac, ..StreamOptions::default() };
    let stream = open_stream(&path, &options).unwrap();
    assert_eq!(stream.spec().channels, 2);
    let decoder = open_audio_decoder_from(Box::new(Cursor::new(read_all(stream))), DecoderOptions::default()).unwrap();
    assert_eq!(decoder.spec().channels, 2);
}

#[test]
fn finer_dsd_keeps_a_higher_pcm_rate() {
    use super::audio_stream::target_rate;
    use crate::decoder::AudioSpec;
    let dsd = |rate| AudioSpec { sample_rate: rate, channels: 2, format: SampleFormat::Dsd };
    assert_eq!(target_rate(dsd(2_822_400), None), Some(88_200));
    assert_eq!(target_rate(dsd(5_644_800), None), Some(176_400));
    assert_eq!(target_rate(dsd(11_289_600), Some(96_000)), Some(88_200));
}

/// WAVE 5.1 en 16 bits.
fn surround_wav(path: &Path, frames: i32) {
    let planes: Vec<Vec<i32>> = (0..6).map(|channel| (0..frames).map(|n| ((n * (channel + 3) * 37) % 20_000) - 10_000).collect()).collect();
    let slices: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
    let mut data = Vec::new();
    write_wav_int(&slices, 16, &mut data);
    let mut file = wav_header(48_000, 6, WavSampleFormat::Int { bits: 16 }, Some(data.len() as u64));
    file.extend(data);
    std::fs::write(path, file).unwrap();
}

#[test]
fn a_stereo_client_gets_multichannel_folded_down() {
    let directory = TempDir::new("fold");
    let path = directory.0.join("a.wav");
    surround_wav(&path, 4_800);

    // Navigateur (sans limite) : le 5.1 part tel quel, comme avant.
    let stream = open_stream(&path, &StreamOptions::default()).unwrap();
    assert!(!stream.is_transcoded());
    assert_eq!(stream.spec().channels, 6);

    // Client stéréo qui lit le WAVE : jamais tel quel, transcodé et réduit.
    let client = ClientFormats::parse("wav,flac,stereo");
    let stream = open_stream_for(&path, &StreamOptions::default(), &client).unwrap();
    assert!(stream.is_transcoded());
    assert_eq!((stream.mime_type(), stream.spec().channels, stream.spec().format), ("audio/flac", 2, SampleFormat::Int { bits: 16 }));
    let (spec, planes) = decode(read_all(stream));
    assert_eq!((spec.channels, planes[0].len()), (2, 4_800));
    assert!(planes[0].iter().any(|&sample| sample != 0));

    // Format imposé (lecteur réseau) : la limite vaut aussi, en WAVE comme en AAC.
    let renderer = ClientFormats::any().with_max_channels(Some(2));
    for format in [StreamFormat::Wav, StreamFormat::Flac, StreamFormat::Aac] {
        let options = StreamOptions { format, ..StreamOptions::default() };
        let stream = open_stream_for(&path, &options, &renderer).unwrap();
        assert_eq!(stream.spec().channels, 2, "{format:?}");
        let decoder = open_audio_decoder_from(Box::new(Cursor::new(read_all(stream))), DecoderOptions::default()).unwrap();
        assert_eq!(decoder.spec().channels, 2, "{format:?}");
    }

    // Limite d'un canal : mono ; reprise en cours de piste comprise.
    let mono = ClientFormats::parse("flac,mono");
    let options = StreamOptions { start_seconds: 0.05, ..StreamOptions::default() };
    let stream = open_stream_for(&path, &options, &mono).unwrap();
    assert_eq!(stream.duration_seconds(), Some(0.05));
    let (spec, planes) = decode(read_all(stream));
    assert_eq!((spec.channels, planes[0].len()), (1, 2_400));
}

#[test]
fn a_multichannel_sacd_area_is_folded_for_a_stereo_client() {
    use crate::decoder::dst::dst_test_encoder::dst_test_signal;
    use crate::decoder::sacd::tests::{FRAME_BYTES, disc_image};
    let directory = TempDir::new("sacd-fold");
    let path = directory.0.join("disque.iso");
    let stereo = dst_test_signal(2, 6 * FRAME_BYTES, 2);
    let surround = dst_test_signal(6, 6 * FRAME_BYTES, 5);
    std::fs::write(&path, disc_image(&[(&stereo, false), (&surround, false)])).unwrap();
    let track = TrackRef::new(&path, "multichannel/1".parse().unwrap());

    let stream = open_stream(track.clone(), &StreamOptions::default()).unwrap();
    assert_eq!(stream.spec().channels, 6, "navigateur : multicanal gardé");

    let client = ClientFormats::any().with_max_channels(Some(2));
    let options = StreamOptions { format: StreamFormat::Flac, ..StreamOptions::default() };
    let stream = open_stream_for(track, &options, &client).unwrap();
    assert_eq!((stream.spec().channels, stream.spec().sample_rate), (2, 88_200));
    let (spec, planes) = decode(read_all(stream));
    assert_eq!((spec.channels, spec.sample_rate, spec.format), (2, 88_200, SampleFormat::Int { bits: 24 }));
    assert!((planes[0].len() as i64 - 3_528).abs() < 64, "{} trames", planes[0].len());
}
