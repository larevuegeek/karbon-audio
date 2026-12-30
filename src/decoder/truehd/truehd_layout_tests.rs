use super::*;

#[test]
fn surround_71_comes_out_in_wave_order() {
    let (layout, planes) = truehd(0b100_1111, false).unwrap().sorted();
    assert_eq!(layout.wave_mask(), Some(0x63F));
    // Dans le flux : L R C LFE Ls Rs Lb Rb.
    assert_eq!(planes, [0, 1, 2, 3, 6, 7, 4, 5]);
}

#[test]
fn refuses_more_than_eight_channels() {
    assert_eq!(truehd(0x1FFF, false), None);
}
