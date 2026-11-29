use super::super::dts_crc::crc16;
use super::*;

#[test]
fn finds_the_core_extension_only_with_a_valid_header_checksum() {
    // Trame Core factice de 64 octets ; en-tête XXCh de 12 octets au mot 8.
    let mut packet = vec![0u8; 96];
    packet[32..36].copy_from_slice(&XXCH_SYNC.to_be_bytes());
    // nuHeaderSizeXXCh − 1 = 11 sur 6 bits, puis le reste de l'en-tête et son CRC.
    packet[36] = 11 << 2;
    let crc = crc16(&packet[36..42]);
    packet[42..44].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(find_core_xxch(&packet, 64, 0), Some(8 * 32));
    // CRC altéré : fausse synchronisation ignorée.
    packet[40] ^= 1;
    assert_eq!(find_core_xxch(&packet, 64, 0), None);
    // Recherche bornée à la trame et au début des données du Core.
    assert_eq!(find_core_xxch(&packet[..20], 64, 0), None);
    assert_eq!(find_core_xxch(&packet, 64, 9), None);
}
