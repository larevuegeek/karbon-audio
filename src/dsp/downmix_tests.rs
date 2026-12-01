use super::downmix::{downmix_stereo, stereo_coefficients};

#[test]
fn surround_51_follows_bs775_and_never_clips() {
    let coefficients = stereo_coefficients(6);
    // L R C LFE Ls Rs : LFE écarté, centre et arrières à −3 dB, puis normalisé
    assert_eq!(coefficients[3], (0.0, 0.0));
    let (left_l, _) = coefficients[0];
    let (left_c, right_c) = coefficients[2];
    assert!((left_c / left_l - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    assert_eq!(left_c, right_c);
    let left_sum: f32 = coefficients.iter().map(|(l, _)| l).sum();
    assert!((left_sum - 1.0).abs() < 1e-6);

    // Plein niveau partout : la sortie reste à 1
    let planes = vec![vec![1.0f32; 4]; 6];
    let mut out = [Vec::new(), Vec::new()];
    downmix_stereo(&planes, 4, &coefficients, &mut out);
    assert!(out[0].iter().chain(&out[1]).all(|s| (*s - 1.0).abs() < 1e-5));
}

#[test]
fn a_centre_only_signal_lands_equally_on_both_sides() {
    let coefficients = stereo_coefficients(5);
    let mut planes = vec![vec![0.0f32; 2]; 5];
    planes[2] = vec![0.5, -0.5];
    let mut out = [Vec::new(), Vec::new()];
    downmix_stereo(&planes, 2, &coefficients, &mut out);
    assert_eq!(out[0], out[1]);
    assert!(out[0][0] > 0.0 && out[0][1] < 0.0);
}

#[test]
fn surround_71_and_61_keep_their_side_channels() {
    // 7.1 : arrières et côtés comptent, le LFE reste écarté.
    let coefficients = stereo_coefficients(8);
    assert_eq!(coefficients[3], (0.0, 0.0));
    assert!(coefficients[6].0 > 0.0 && coefficients[6].1 == 0.0);
    assert!(coefficients[7].1 > 0.0 && coefficients[7].0 == 0.0);
    let planes = vec![vec![1.0f32; 3]; 8];
    let mut out = [Vec::new(), Vec::new()];
    downmix_stereo(&planes, 3, &coefficients, &mut out);
    assert!(out[0].iter().chain(&out[1]).all(|s| *s <= 1.0 + 1e-5));
    // 6.1 : l'arrière centre des deux côtés à parts égales.
    let coefficients = stereo_coefficients(7);
    assert_eq!(coefficients[4].0, coefficients[4].1);
    assert!(coefficients[4].0 > 0.0);
}

#[test]
fn the_downmixed_decoder_folds_to_stereo_or_mono() {
    use super::DownmixedDecoder;
    use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};

    /// Une trame 5.1 en entiers 16 bits : centre seul.
    struct Centre {
        planes: Vec<Vec<i32>>,
        done: bool,
    }
    impl AudioDecoder for Centre {
        fn spec(&self) -> AudioSpec {
            AudioSpec { sample_rate: 48_000, channels: 6, format: SampleFormat::Int { bits: 16 } }
        }
        fn total_frames(&self) -> Option<u64> {
            Some(4)
        }
        fn next_block(&mut self) -> std::io::Result<Option<AudioBlock<'_>>> {
            if std::mem::replace(&mut self.done, true) {
                return Ok(None);
            }
            Ok(Some(AudioBlock { spec: self.spec(), frames: 4, planes: AudioPlanes::Int(&self.planes) }))
        }
        fn seek(&mut self, frame: u64) -> std::io::Result<u64> {
            self.done = frame >= 4;
            Ok(frame.min(4))
        }
    }
    let centre = || {
        let mut planes = vec![vec![0i32; 4]; 6];
        planes[2] = vec![16_384; 4];
        Box::new(Centre { planes, done: false })
    };

    let mut stereo = DownmixedDecoder::new(centre(), 2).unwrap();
    assert_eq!((stereo.spec().channels, stereo.spec().format, stereo.total_frames()), (2, SampleFormat::Float, Some(4)));
    let block = stereo.next_block().unwrap().unwrap();
    let (left, right) = (block.float_plane(0).unwrap().to_vec(), block.float_plane(1).unwrap().to_vec());
    assert_eq!(left, right);
    assert!(left[0] > 0.1 && left[0] < 0.5, "{}", left[0]);
    assert!(stereo.next_block().unwrap().is_none());

    let mut mono = DownmixedDecoder::new(centre(), 1).unwrap();
    assert_eq!(mono.spec().channels, 1);
    let block = mono.next_block().unwrap().unwrap();
    assert!((block.float_plane(0).unwrap()[0] - left[0]).abs() < 1e-6);
    assert!(block.float_plane(1).is_none());

    // Rien à réduire : refusé.
    assert!(DownmixedDecoder::new(centre(), 6).is_err());
}
