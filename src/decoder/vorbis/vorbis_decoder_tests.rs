use super::*;
use crate::source::format::ogg::{OggPacketReader, OggReader, OggStreamEvent, read_ogg_stream_start};
use std::io::Cursor;

const STEREO: &[u8] = include_bytes!("../ogg/ogg_fixture_vorbis_stereo.ogg");

/// Paquets d'un fichier Ogg Vorbis : identification, configuration, paquets audio.
fn packets(bytes: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
    let mut pages = OggReader::new(Box::new(Cursor::new(bytes.to_vec()))).unwrap();
    let start = read_ogg_stream_start(&mut pages, 0).unwrap();
    let stream = &start.streams[0];
    let identification = stream.packet.clone().unwrap();
    let mut reader = OggPacketReader::new(pages, stream.serial);
    reader
        .reposition(start.data_offset, Some(stream.sequence))
        .unwrap();
    let (mut setup, mut audio) = (Vec::new(), Vec::new());
    while let OggStreamEvent::Page(_) = reader.next_page().unwrap() {
        for index in 0..reader.packet_count() {
            let packet = reader.packet(index).to_vec();
            match packet.first() {
                Some(5) => setup = packet,
                Some(kind) if kind & 1 == 0 => audio.push(packet),
                _ => {}
            }
        }
    }
    (identification, setup, audio)
}

fn frames(decoder: &mut VorbisDecoder, packet: &[u8]) -> io::Result<usize> {
    decoder.decode(packet).map(|block| block.frames)
}

#[test]
fn first_packet_primes_the_overlap_and_later_packets_render_overlaps() {
    let (identification, setup, audio) = packets(STEREO);
    for gapless in [true, false] {
        let mut decoder = VorbisDecoder::new(&identification, &setup, gapless).unwrap();
        let sizes: Vec<usize> = audio
            .iter()
            .map(|packet| decoder.block_size(decoder.packet_block(packet).unwrap()))
            .collect();
        assert!(
            sizes.contains(&256) && sizes.contains(&2048),
            "blocs courts et longs attendus"
        );
        assert_eq!(
            frames(&mut decoder, &audio[0]).unwrap(),
            if gapless { 0 } else { sizes[0] / 2 }
        );
        for index in 1..audio.len() {
            assert_eq!(
                frames(&mut decoder, &audio[index]).unwrap(),
                (sizes[index - 1] + sizes[index]) / 4
            );
        }
        decoder.reset();
        assert_eq!(
            frames(&mut decoder, &audio[7]).unwrap(),
            if gapless { 0 } else { sizes[7] / 2 }
        );
    }
}

#[test]
fn rejected_packets_leave_the_decoder_state_untouched() {
    let (identification, setup, audio) = packets(STEREO);
    let mut reference = VorbisDecoder::new(&identification, &setup, true).unwrap();
    let mut decoder = VorbisDecoder::new(&identification, &setup, true).unwrap();
    for packet in &audio[..5] {
        frames(&mut reference, packet).unwrap();
        frames(&mut decoder, packet).unwrap();
    }
    // En-tête et paquet vide : refusés sans effet sur la suite.
    assert!(frames(&mut decoder, &setup).is_err());
    assert!(frames(&mut decoder, &[]).is_err());
    assert_eq!(decoder.packet_block(&setup), None);
    assert_eq!(decoder.packet_block(&[]), None);
    let expected: Vec<f32> = {
        let block = reference.decode(&audio[5]).unwrap();
        (0..2)
            .flat_map(|channel| block.float_plane(channel).unwrap().to_vec())
            .collect()
    };
    let block = decoder.decode(&audio[5]).unwrap();
    let actual: Vec<f32> = (0..2)
        .flat_map(|channel| block.float_plane(channel).unwrap().to_vec())
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn truncated_audio_packets_decode_partially_without_error() {
    let (identification, setup, audio) = packets(STEREO);
    let mut decoder = VorbisDecoder::new(&identification, &setup, true).unwrap();
    frames(&mut decoder, &audio[0]).unwrap();
    for packet in &audio[1..12] {
        // Fin de paquet anticipée dans les planchers ou les résidus : décodage partiel.
        for length in [packet.len() / 4, packet.len() / 2, packet.len() - 1] {
            let _ = frames(&mut decoder, &packet[..length.max(1)]);
        }
        frames(&mut decoder, packet).unwrap();
    }
}

/// Mesure manuelle : `OGG_SPEED_FILE=<fichier> cargo test --release vorbis_speed -- --ignored --nocapture`.
#[cfg(feature = "compare-symphonia")]
#[test]
#[ignore = "mesure de vitesse manuelle"]
fn vorbis_speed() {
    use crate::decoder::{DecoderOptions, open_audio_decoder_from};
    use std::time::Instant;
    let Ok(path) = std::env::var("OGG_SPEED_FILE") else {
        return;
    };
    let bytes: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let mut best = f64::MAX;
    let mut frames = 0;
    for _ in 0..8 {
        let started = Instant::now();
        let mut decoder =
            open_audio_decoder_from(Box::new(Cursor::new(bytes.clone())), DecoderOptions::default()).unwrap();
        frames = 0;
        while let Some(block) = decoder.next_block().unwrap() {
            frames += block.frames;
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    println!("maison : {frames} échantillons, {:.2} ms", best * 1000.0);
    let mut best = f64::MAX;
    for _ in 0..8 {
        use symphonia::core::codecs::audio::AudioDecoderOptions;
        use symphonia::core::formats::TrackType;
        let started = Instant::now();
        let source = symphonia::core::io::MediaSourceStream::new(
            Box::new(Cursor::new(bytes.clone())),
            Default::default(),
        );
        let mut format = symphonia::default::get_probe()
            .probe(
                &Default::default(),
                source,
                Default::default(),
                Default::default(),
            )
            .unwrap();
        let track = format.default_track(TrackType::Audio).unwrap();
        let parameters = track.codec_params.as_ref().unwrap().audio().unwrap().clone();
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&parameters, &AudioDecoderOptions::default())
            .unwrap();
        while let Ok(Some(packet)) = format.next_packet() {
            let _ = decoder.decode(&packet);
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    println!("Symphonia : {:.2} ms", best * 1000.0);
}

/// Comme le banc : les deux moteurs alternent bloc par bloc, chacun chronométré à part.
#[cfg(feature = "compare-symphonia")]
#[test]
#[ignore = "mesure de vitesse manuelle"]
fn vorbis_speed_lockstep() {
    use crate::decoder::{DecoderOptions, open_audio_decoder_from};
    use std::time::Instant;
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::TrackType;
    let Ok(path) = std::env::var("OGG_SPEED_FILE") else {
        return;
    };
    let bytes: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let mut best = [f64::MAX; 2];
    for _ in 0..5 {
        let mut ours =
            open_audio_decoder_from(Box::new(Cursor::new(bytes.clone())), DecoderOptions::default()).unwrap();
        let source = symphonia::core::io::MediaSourceStream::new(
            Box::new(Cursor::new(bytes.clone())),
            Default::default(),
        );
        let mut format = symphonia::default::get_probe()
            .probe(
                &Default::default(),
                source,
                Default::default(),
                Default::default(),
            )
            .unwrap();
        let track = format.default_track(TrackType::Audio).unwrap();
        let parameters = track.codec_params.as_ref().unwrap().audio().unwrap().clone();
        let mut theirs = symphonia::default::get_codecs()
            .make_audio_decoder(&parameters, &AudioDecoderOptions::default())
            .unwrap();
        let (mut ours_time, mut theirs_time) = (0.0, 0.0);
        let (mut ours_buffer, mut theirs_buffer) = (Vec::<f32>::new(), Vec::<f32>::new());
        let (mut ours_done, mut theirs_done) = (false, false);
        while !(ours_done && theirs_done) {
            if !ours_done && (ours_buffer.len() <= theirs_buffer.len() || theirs_done) {
                let started = Instant::now();
                let block = ours.next_block().unwrap();
                ours_time += started.elapsed().as_secs_f64();
                match block {
                    Some(block) => {
                        for frame in 0..block.frames {
                            for channel in 0..usize::from(block.spec.channels) {
                                ours_buffer.push(block.float_plane(channel).unwrap()[frame]);
                            }
                        }
                    }
                    None => ours_done = true,
                }
            } else if !theirs_done {
                let started = Instant::now();
                let mut decoded = None;
                while let Ok(Some(packet)) = format.next_packet() {
                    if let Ok(buffer) = theirs.decode(&packet) {
                        let mut values: Vec<f32> = Vec::new();
                        buffer.copy_to_vec_interleaved(&mut values);
                        decoded = Some(values);
                        break;
                    }
                }
                theirs_time += started.elapsed().as_secs_f64();
                match decoded {
                    Some(values) => theirs_buffer.extend(values),
                    None => theirs_done = true,
                }
            }
            let count = ours_buffer.len().min(theirs_buffer.len());
            ours_buffer.drain(..count);
            theirs_buffer.drain(..count);
        }
        best[0] = f64::min(best[0], ours_time);
        best[1] = f64::min(best[1], theirs_time);
    }
    println!(
        "alterné : maison {:.2} ms, Symphonia {:.2} ms",
        best[0] * 1000.0,
        best[1] * 1000.0
    );
}

/// Export manuel : `OGG_DUMP=<fichier>;<sortie>` écrit les flottants entrelacés.
#[test]
#[ignore = "export manuel"]
fn vorbis_dump() {
    use crate::decoder::DecoderOptions;
    let Ok(spec) = std::env::var("OGG_DUMP") else {
        return;
    };
    for pair in spec.split('|') {
        let (input, output) = pair.split_once(';').unwrap();
        let mut decoder =
            crate::decoder::open_audio_decoder(input, DecoderOptions::default()).unwrap();
        let mut bytes = Vec::new();
        while let Some(block) = decoder.next_block().unwrap() {
            for frame in 0..block.frames {
                for channel in 0..usize::from(block.spec.channels) {
                    bytes.extend(block.float_plane(channel).unwrap()[frame].to_le_bytes());
                }
            }
        }
        std::fs::write(output, bytes).unwrap();
    }
}
