use super::*;
use std::io::Cursor;

// 0,2 s de stéréo à 44,1 kHz encodés par les codecs ACM de Windows ; les `.pcm` sont leur
// décodage par ces mêmes codecs (16 bits entrelacés).
const IMA: &[u8] = include_bytes!("adpcm_fixture_ima.wav");
const IMA_PCM: &[u8] = include_bytes!("adpcm_fixture_ima.pcm");
const MS: &[u8] = include_bytes!("adpcm_fixture_ms.wav");
const MS_PCM: &[u8] = include_bytes!("adpcm_fixture_ms.pcm");

fn reference(pcm: &[u8]) -> Vec<Vec<i32>> {
    let mut planes = vec![Vec::new(), Vec::new()];
    for (index, sample) in pcm.chunks_exact(2).enumerate() {
        planes[index % 2].push(i32::from(i16::from_le_bytes([sample[0], sample[1]])));
    }
    planes
}

fn decode(decoder: &mut AdpcmDecoder) -> Vec<Vec<i32>> {
    let mut planes = vec![Vec::new(), Vec::new()];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.int_plane(channel).unwrap());
        }
    }
    planes
}

#[test]
fn ima_and_microsoft_adpcm_match_the_windows_codecs() {
    for (file, pcm) in [(IMA, IMA_PCM), (MS, MS_PCM)] {
        let mut decoder = AdpcmDecoder::from_wave(Box::new(Cursor::new(file.to_vec()))).unwrap();
        let expected = reference(pcm);
        assert_eq!(decoder.spec(), AudioSpec { sample_rate: 44_100, channels: 2, format: SampleFormat::Int { bits: 16 } });
        assert_eq!(decoder.total_frames(), Some(expected[0].len() as u64));
        assert_eq!(decode(&mut decoder), expected);
    }
}

#[test]
fn seeking_lands_on_the_exact_sample_even_inside_a_block() {
    for (file, pcm) in [(IMA, IMA_PCM), (MS, MS_PCM)] {
        let expected = reference(pcm);
        let mut decoder = AdpcmDecoder::from_wave(Box::new(Cursor::new(file.to_vec()))).unwrap();
        for target in [5_000usize, 2_041, 0] {
            assert_eq!(decoder.seek(target as u64).unwrap(), target as u64);
            let rest = decode(&mut decoder);
            assert_eq!(rest[0], expected[0][target..]);
            assert_eq!(rest[1], expected[1][target..]);
        }
    }
}

#[test]
fn a_truncated_file_plays_its_whole_blocks() {
    let mut file = MS.to_vec();
    file.truncate(file.len() - 3_000);
    let mut decoder = AdpcmDecoder::from_wave(Box::new(Cursor::new(file))).unwrap();
    let decoded = decode(&mut decoder);
    let expected = reference(MS_PCM);
    assert!(decoded[0].len() > 4_000 && decoded[0].len() < expected[0].len());
    assert_eq!(decoded[0], expected[0][..decoded[0].len()]);
}

#[test]
fn the_generic_factory_opens_adpcm_wave_files() {
    let mut decoder = crate::decoder::open_audio_decoder_from(Box::new(Cursor::new(IMA.to_vec())), crate::decoder::DecoderOptions::default()).unwrap();
    let mut frames = 0;
    while let Some(block) = decoder.next_block().unwrap() {
        frames += block.frames;
    }
    assert_eq!(frames, IMA_PCM.len() / 4);
}
