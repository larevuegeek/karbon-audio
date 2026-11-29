use super::*;

#[test]
fn splits_units_and_derives_the_output_layout() {
    let stream = include_bytes!("ac3_fixture_51.eac3");
    let frames = split_unit(stream).unwrap();
    assert_eq!(frames.count, 1);
    let decoder = Ac3FrameDecoder::from_unit(stream).unwrap();
    assert_eq!((decoder.spec().channels, decoder.spec().sample_rate), (6, 48_000));
    assert!(split_unit(&stream[..100]).is_err());
    assert!(split_unit(&[0u8; 16]).is_err());
}
