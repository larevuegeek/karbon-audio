use super::*;

fn layouts(channels: u16, sample: HardwareSample, valid_bits: u8) -> Vec<String> {
    let candidate = SampleCandidate { sample, valid_bits, lossless: true };
    wave_variants(352_800, channels, candidate).iter().map(WaveFormat::layout).collect()
}

#[test]
fn packed_stereo_also_tries_null_mask_and_plain_format() {
    assert_eq!(layouts(2, HardwareSample::S24Packed, 24), ["extensible, masque 0x3", "extensible, masque 0x0", "simple"]);
}

#[test]
fn twenty_four_in_thirty_two_keeps_the_extension() {
    // Bits utiles ≠ conteneur : WAVEFORMATEX simple ne sait pas le décrire.
    assert_eq!(layouts(2, HardwareSample::S32Le, 24), ["extensible, masque 0x3", "extensible, masque 0x0"]);
}

#[test]
fn five_one_tries_side_layout_before_null_mask() {
    assert_eq!(
        layouts(6, HardwareSample::S24Packed, 24),
        ["extensible, masque 0x3f", "extensible, masque 0x60f", "extensible, masque 0x0"]
    );
}
