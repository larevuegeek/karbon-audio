use super::*;

fn first_plane(decoder: &FrameDecoder) -> Vec<f32> {
    match decoder.planes() {
        AudioPlanes::Float(planes) => planes[0][..decoder.samples()].to_vec(),
        _ => panic!("sortie flottante attendue"),
    }
}

#[test]
fn rejects_truncated_frames_and_shifts_decoded_samples() {
    let fixture = include_bytes!("dts_fixture_51.dts");
    let mut decoder = FrameDecoder::new();
    assert!(decoder.decode(&fixture[..1000]).is_err());
    assert_eq!(decoder.decode(&fixture[..2012]).unwrap(), 512);
    assert_eq!(decoder.samples(), 512);
    let tail = first_plane(&decoder)[100..512].to_vec();
    decoder.shift(100);
    assert_eq!(decoder.samples(), 412);
    assert_eq!(first_plane(&decoder), tail);
    // Mot de synchronisation altéré : refus sans toucher à la disposition.
    let mut corrupted = fixture[..2012].to_vec();
    corrupted[0] = 0;
    assert!(decoder.decode(&corrupted).is_err());
    let layout = decoder.layout().unwrap();
    assert_eq!(layout.channels(), 6);
    assert_eq!(layout.format, DtsFormat::Float);
    assert_eq!(layout.output_samples(512), 512);
}

#[test]
fn outputs_the_core_in_wave_order() {
    let fixture = include_bytes!("dts_fixture_51.dts");
    let mut decoder = FrameDecoder::new();
    decoder.decode(&fixture[..2012]).unwrap();
    // 5.1 : L, R, C, LFE, Ls, Rs.
    let layout = decoder.layout().unwrap();
    assert_eq!(
        layout.speakers.speakers(),
        [
            SPEAKER_L,
            SPEAKER_R,
            SPEAKER_C,
            SPEAKER_LFE1,
            SPEAKER_LS,
            SPEAKER_RS
        ]
        .map(|s| s as u8)
    );
}

#[test]
fn rejects_a_lone_substream_without_lossless_data() {
    let mut decoder = FrameDecoder::new();
    let mut packet = vec![0u8; 64];
    packet[..4].copy_from_slice(&EXSS_SYNC.to_be_bytes());
    assert!(decoder.decode(&packet).is_err());
    assert!(decoder.layout().is_none());
}

#[test]
fn maps_primary_channels_to_speakers() {
    assert_eq!(primary_speakers(0), [SPEAKER_C]);
    assert_eq!(primary_speakers(3), [SPEAKER_L, SPEAKER_R]);
    assert_eq!(primary_speakers(6), [SPEAKER_L, SPEAKER_R, SPEAKER_CS]);
    assert_eq!(
        primary_speakers(9),
        [SPEAKER_C, SPEAKER_L, SPEAKER_R, SPEAKER_LS, SPEAKER_RS]
    );
    for (amode, count) in [1, 2, 2, 2, 2, 3, 3, 4, 4, 5].into_iter().enumerate() {
        assert_eq!(primary_speakers(amode as u8).len(), count);
    }
}
