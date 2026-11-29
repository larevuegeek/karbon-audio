use super::*;

#[test]
fn silence_frame_gives_silence_for_every_frame_size() {
    for channels in [1, 2] {
        let mut decoder = CeltDecoder::new(channels);
        let mut pcm = vec![1f32; 960 * channels];
        for frame_size in [120, 240, 480, 960] {
            assert!(decoder.decode(CeltInput::Owned(&[0xFF, 0xFF]), &mut pcm, frame_size));
            assert!(pcm[..frame_size * channels].iter().all(|value| value.abs() < 1e-20));
        }
        assert!(!decoder.decode(CeltInput::Owned(&[0xFF, 0xFF]), &mut pcm, 100));
    }
}

#[test]
fn concealment_after_random_frames_stays_finite() {
    let mut seed = 99u32;
    for channels in [1, 2] {
        let mut decoder = CeltDecoder::new(channels);
        let mut pcm = vec![0f32; 960 * channels];
        for round in 0..400 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let frame_size = 120 << (round % 4);
            if round % 7 < 2 {
                decoder.decode(CeltInput::Lost, &mut pcm, frame_size);
            } else {
                let len = 2 + (seed >> 24) as usize % 200;
                let data: Vec<u8> = (0..len).map(|i| (seed.rotate_left(i as u32) >> 3) as u8).collect();
                decoder.set_stream_channels(1 + (round % 3 == 0 && channels == 2) as usize);
                decoder.set_start_band(if round % 5 == 0 { 17 } else { 0 });
                decoder.decode(CeltInput::Owned(&data), &mut pcm, frame_size);
            }
            assert!(pcm[..frame_size * channels].iter().all(|value| value.is_finite()), "trame {round}");
        }
    }
}

#[test]
fn comb_filter_without_gain_leaves_the_signal_untouched() {
    let mut memory: Vec<f32> = (0..2048).map(|i| (i as f32 * 0.1).sin()).collect();
    let original = memory.clone();
    comb_filter(&mut memory, 1500, 100, 100, 240, 0.0, 0.0, 0, 0);
    assert_eq!(memory, original);
    let mut out = [0f32; 120];
    comb_filter_into(&memory, 1500, &mut out, 100, 0.0, 1);
    assert_eq!(&out[..], &original[1500..1620]);
    // Gain constant : y = x + g·(motif de prise autour de x[n - T]).
    comb_filter_into(&memory, 1500, &mut out, 100, 0.5, 2);
    let expected = original[1500]
        + 0.5 * COMB_GAINS[2][0] * original[1400]
        + 0.5 * COMB_GAINS[2][1] * (original[1401] + original[1399]);
    assert!((out[0] - expected).abs() < 1e-6);
}
