use super::*;

#[test]
fn positions_follow_the_wave_order() {
    assert_eq!(pulse_positions(1), [0]);
    assert_eq!(pulse_positions(2), [1, 2]);
    // 5.1 : AvG AvD C LFE ArG ArD.
    assert_eq!(pulse_positions(6), [1, 2, 3, 7, 5, 6]);
    // 7.1 : AvG AvD C LFE ArG ArD LatG LatD.
    assert_eq!(pulse_positions(8), [1, 2, 3, 7, 5, 6, 10, 11]);
    // Disposition inconnue : canaux auxiliaires.
    assert_eq!(pulse_positions(10), (12..22).collect::<Vec<_>>());
}

#[test]
fn every_known_layout_gives_one_position_per_channel() {
    for channels in 1..=8 {
        assert_eq!(pulse_positions(channels).len(), usize::from(channels), "{channels} canaux");
    }
}

#[test]
fn formats_and_their_depth() {
    assert_eq!(pulse_format(HardwareSample::S24Packed), FORMAT_S24LE);
    assert_eq!(pulse_format(HardwareSample::S24In32Low), FORMAT_S24_32LE);
    assert_eq!(pulse_format_bits(FORMAT_S16LE), Some(16));
    assert_eq!(pulse_format_bits(FORMAT_S24_32LE), Some(24));
    assert_eq!(pulse_format_bits(FORMAT_FLOAT32LE), Some(32));
    assert_eq!(pulse_format_bits(0), None);
}
