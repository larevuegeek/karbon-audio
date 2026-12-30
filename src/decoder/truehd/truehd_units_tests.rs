use super::*;

#[test]
fn skips_interleaved_ac3_frames() {
    // AC-3 48 kHz à 640 kbit/s : 2 560 octets.
    let mut data = vec![0; 2560];
    data[..6].copy_from_slice(&[0x0B, 0x77, 0, 0, 36, 8 << 3]);
    data.extend([0xF0, 0x03, 0, 0, 1, 2]);
    let units: Vec<_> = Units::new(&data).collect();
    assert_eq!(units, [Ok(&data[2560..])]);
}

#[test]
fn reports_an_incomplete_unit() {
    assert!(Units::new(&[0xF0, 0x10, 0, 0, 1]).eq([Err(Error::Truncated)]));
    assert!(Units::new(&[0xF0, 0x00, 0, 0, 1]).eq([Err(Error::Truncated)]));
    assert_eq!(Units::new(&[0; 64]).count(), 0);
}
