use super::*;

#[test]
fn alternate_masks_differ_from_the_standard_one() {
    for channels in 1..=8 {
        for &mask in alternate_channel_masks(channels) {
            assert_ne!(mask, channel_mask(channels), "{channels} canaux");
            assert_eq!(mask.count_ones(), u32::from(channels), "{channels} canaux : un bit par canal");
        }
    }
}

#[test]
fn dop_tries_every_24_bit_container() {
    let spec = AudioSpec { sample_rate: 2_822_400, channels: 2, format: SampleFormat::Dsd };
    let wasapi: Vec<_> = sample_candidates(&spec, false).iter().map(|c| c.sample).collect();
    assert_eq!(wasapi, [HardwareSample::S24Packed, HardwareSample::S32Le]);
    let alsa: Vec<_> = sample_candidates(&spec, true).iter().map(|c| c.sample).collect();
    assert_eq!(alsa, [HardwareSample::S24Packed, HardwareSample::S24In32Low, HardwareSample::S32Le]);
}
