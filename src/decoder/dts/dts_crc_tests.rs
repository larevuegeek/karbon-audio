use super::*;

#[test]
fn computes_the_ccitt_crc_of_annex_b() {
    // CRC-16 CCITT, valeur initiale 0xFFFF : 0x29B1 pour « 123456789 » ; un message suivi
    // de son CRC donne 0.
    assert_eq!(crc16(b"123456789"), 0x29B1);
    let mut message = b"123456789".to_vec();
    message.extend(0x29B1u16.to_be_bytes());
    assert_eq!(crc16(&message), 0);
}

#[test]
fn checks_byte_aligned_ranges_that_end_with_their_crc() {
    let mut data = vec![0xAAu8, 0x55, 1, 2, 3, 4];
    let crc = crc16(&data[2..]);
    data.extend(crc.to_be_bytes());
    assert!(crc_range_valid(&data, 16, data.len() * 8));
    // Bit inversé, plage non alignée, trop courte ou hors des données : refus.
    data[3] ^= 0x10;
    assert!(!crc_range_valid(&data, 16, data.len() * 8));
    data[3] ^= 0x10;
    assert!(!crc_range_valid(&data, 17, data.len() * 8));
    assert!(!crc_range_valid(&data, 16, 24));
    assert!(!crc_range_valid(&data, 16, data.len() * 8 + 8));
}

#[test]
fn sums_the_lbr_frame_chunk_without_its_stored_checksum() {
    let header = [0x0Au8, 7];
    let payload = [1u8, 2, 3, 250, 251];
    let sum = header
        .iter()
        .chain(&payload)
        .map(|&byte| u16::from(byte))
        .sum::<u16>();
    assert!(lbr_checksum_valid(&header, sum, &payload));
    assert!(!lbr_checksum_valid(&header, sum ^ 1, &payload));
}

#[test]
fn failed_checks_reject_only_when_enforced() {
    let mut check = CrcCheck::default();
    assert!(check.accept(CrcKind::XbrHeader, true));
    assert!(!check.accept(CrcKind::XbrHeader, false));
    assert_eq!(check.counts[CrcKind::XbrHeader as usize], [2, 1]);
    // Contrôles seulement comptés (mesures) : la composante est gardée.
    ENFORCED_OVERRIDE.with(|enforced| enforced.set(Some(0)));
    let mut measured = CrcCheck::default();
    ENFORCED_OVERRIDE.with(|enforced| enforced.set(None));
    assert!(measured.accept(CrcKind::XbrHeader, false));
    assert_eq!(measured.counts[CrcKind::XbrHeader as usize], [1, 1]);
}
