use super::*;
use crate::decoder::AudioDecoder;
use std::io::Cursor;
use std::time::Instant;

/// Mesure locale : `FLAC_BENCH=<fichier> cargo test --release flac_decode_speed -- --ignored --nocapture`.
#[test]
#[ignore]
fn flac_decode_speed() {
    let path = std::env::var("FLAC_BENCH").expect("FLAC_BENCH");
    let data: std::sync::Arc<[u8]> = std::fs::read(path).unwrap().into();
    let mut best = f64::MAX;
    let mut frames = 0u64;
    let mut rate = 0;
    for _ in 0..7 {
        let started = Instant::now();
        let mut decoder = FlacDecoder::from_source(Box::new(Cursor::new(data.clone()))).unwrap();
        rate = decoder.spec().sample_rate;
        frames = 0;
        while let Some(block) = decoder.next_block().unwrap() {
            frames += block.frames as u64;
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    let seconds = frames as f64 / f64::from(rate);
    println!("{frames} trames, meilleur {:.2} ms, {:.0}x temps réel", best * 1e3, seconds / best);
    #[cfg(feature = "compare-symphonia")]
    {
        use symphonia::core::codecs::audio::AudioDecoderOptions;
        use symphonia::core::formats::{FormatOptions, TrackType};
        use symphonia::core::io::MediaSourceStream;
        let mut best = f64::MAX;
        for _ in 0..7 {
            let started = Instant::now();
            let source = MediaSourceStream::new(Box::new(Cursor::new(data.clone())), Default::default());
            let mut format = symphonia::default::get_probe()
                .probe(&Default::default(), source, FormatOptions::default(), Default::default())
                .unwrap();
            let track = format.default_track(TrackType::Audio).unwrap();
            let mut decoder = symphonia::default::get_codecs()
                .make_audio_decoder(track.codec_params.as_ref().unwrap().audio().unwrap(), &AudioDecoderOptions::default())
                .unwrap();
            while let Ok(Some(packet)) = format.next_packet() {
                let _ = decoder.decode(&packet);
            }
            best = best.min(started.elapsed().as_secs_f64());
        }
        println!("Symphonia : meilleur {:.2} ms, {:.0}x temps réel", best * 1e3, seconds / best);
    }
}

#[test]
fn raw_frames_without_native_header_decode_like_the_original() {
    use crate::source::format::flac::read_flac_metadata;
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files/flac/subset");
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    let mut checked = 0;
    for entry in entries.flatten().take(12) {
        let data = std::fs::read(entry.path()).unwrap();
        let Ok(metadata) = read_flac_metadata(&mut Cursor::new(data.clone())) else { continue };
        let decode = |mut decoder: FlacDecoder| {
            let mut samples = Vec::new();
            while let Some(block) = decoder.next_block().unwrap() {
                for channel in 0..usize::from(block.spec.channels) {
                    samples.extend_from_slice(block.int_plane(channel).unwrap());
                }
            }
            samples
        };
        let original = decode(FlacDecoder::from_source(Box::new(Cursor::new(data.clone()))).unwrap());
        // Seules les trames, précédées de quelques octets parasites.
        let mut raw = vec![0x12, 0x34, 0xFF, 0x00];
        raw.extend_from_slice(&data[metadata.audio_offset as usize..]);
        let Ok(decoder) = FlacDecoder::from_raw_frames(Box::new(Cursor::new(raw))) else { continue };
        assert_eq!(decode(decoder), original, "{}", entry.path().display());
        checked += 1;
    }
    assert!(checked > 0);
}

/// FLAC muet : `count` trames de 4096 échantillons, `total` annoncé dans l'en-tête.
fn silent_flac(count: u32, total: u64) -> Vec<u8> {
    use crate::decoder::flac::flac_crc::{crc8, crc16};
    let mut bytes = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0".to_vec();
    bytes.extend((44_100u64 << 44 | 1 << 41 | 15 << 36 | total).to_be_bytes());
    bytes.extend([0; 16]);
    for number in 0..count {
        let mut frame = vec![0xFF, 0xF8, 0xC9, 0x18];
        match number {
            0..0x80 => frame.push(number as u8),
            _ => frame.extend([0xC0 | (number >> 6) as u8, 0x80 | (number & 0x3F) as u8]),
        }
        frame.push(crc8(&frame));
        frame.extend([0; 6]);
        frame.extend(crc16(&frame).to_be_bytes());
        bytes.extend(frame);
    }
    bytes
}

/// Encodage au fil de l'eau : la longueur, laissée à 0, vient de la dernière trame.
#[test]
fn a_streamed_file_gets_its_length_from_its_last_frame() {
    for (count, total) in [(1, 0), (300, 0), (300, 300 * 4096)] {
        let mut decoder = FlacDecoder::from_source(Box::new(Cursor::new(silent_flac(count, total)))).unwrap();
        let expected = u64::from(count) * 4096;
        assert_eq!(decoder.total_frames(), Some(expected));
        let mut frames = 0;
        while let Some(block) = decoder.next_block().unwrap() {
            frames += block.frames as u64;
        }
        assert_eq!(frames, expected);
    }
}
