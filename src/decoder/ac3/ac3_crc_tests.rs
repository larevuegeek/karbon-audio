use super::*;

#[test]
fn appended_crc_cancels_the_register() {
    let mut data = b"RustMusic AC-3".to_vec();
    let crc = crc16(&data);
    data.extend_from_slice(&crc.to_be_bytes());
    assert_eq!(crc16(&data), 0);
    assert_ne!(crc16(&data[..data.len() - 1]), 0);
}
