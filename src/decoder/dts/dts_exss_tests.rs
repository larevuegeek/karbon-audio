use super::super::dts_test_streams::{BitWriter, extension_substream};
use super::*;

#[test]
fn locates_the_lossless_component_of_the_first_asset() {
    let xll = vec![0x41, 0xA2, 0x95, 0x47, 1, 2, 3, 4];
    let substream = extension_substream(&xll, 24);
    let mut parser = ExssParser::default();
    let (size, asset) = parser.parse(&substream).unwrap();
    assert_eq!(size, substream.len());
    assert_eq!(asset.extension_mask, EXSS_XLL);
    assert!(asset.one_to_one);
    assert_eq!(asset.xll.size, xll.len());
    assert_eq!(
        &substream[asset.xll.offset..asset.xll.offset + asset.xll.size],
        &xll[..]
    );
    assert!(!asset.xll_sync_present);
}

#[test]
fn rejects_truncated_or_foreign_substreams_without_panicking() {
    let substream = extension_substream(&[0x41, 0xA2, 0x95, 0x47, 0, 0, 0, 0], 16);
    let mut parser = ExssParser::default();
    for length in 0..substream.len() {
        assert!(parser.parse(&substream[..length]).is_err(), "{length}");
    }
    let mut foreign = substream.clone();
    foreign[0] = 0x7F;
    assert!(parser.parse(&foreign).is_err());
    // Plusieurs actifs : non pris en charge, comme le décodeur de référence.
    let mut writer = BitWriter::default();
    writer.put(u64::from(EXSS_SYNC), 32);
    writer.put(0, 11);
    writer.put(31, 8);
    writer.put(63, 16);
    writer.put(1, 1);
    writer.put(0, 9);
    writer.put(0, 3);
    writer.put(1, 3);
    writer.pad_to(64);
    assert!(parser.parse(&writer.into_bytes()).is_err());
}

#[test]
fn counts_speaker_pairs_in_activity_masks() {
    // C, L/R, Ls/Rs, LFE : 6 canaux ; Lw/Rw (bit 10) compte double.
    assert_eq!(count_mask_channels(0x000F), 6);
    assert_eq!(count_mask_channels(0x0400), 2);
    assert_eq!(count_mask_channels(0x0001), 1);
}
