//! CRC des trames FLAC (RFC 9639, section 9.1) : CRC-8 de l'en-tête, CRC-16 de la trame.
//! Polynômes 0x07 et 0x8005, valeur initiale 0, bits de poids fort d'abord.
//! Tables calculées à la compilation ; le CRC-16 traite seize octets par tour (« slicing-by-16 »).

const fn crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

const fn crc16_tables() -> [[u16; 256]; 16] {
    let mut tables = [[0u16; 256]; 16];
    let mut index = 0;
    while index < 256 {
        let mut crc = (index as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
            bit += 1;
        }
        tables[0][index] = crc;
        index += 1;
    }
    // tables[k][i] : CRC de l'octet i suivi de k octets nuls.
    let mut level = 1;
    while level < 16 {
        let mut index = 0;
        while index < 256 {
            let previous = tables[level - 1][index];
            tables[level][index] = (previous << 8) ^ tables[0][(previous >> 8) as usize];
            index += 1;
        }
        level += 1;
    }
    tables
}

static CRC8: [u8; 256] = crc8_table();
static CRC16: [[u16; 256]; 16] = crc16_tables();

pub(crate) fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, &byte| CRC8[(crc ^ byte) as usize])
}

pub(crate) fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    let mut chunks = data.chunks_exact(16);
    for chunk in &mut chunks {
        // Le CRC courant se combine aux deux premiers octets ; les autres sont indépendants.
        let high = (crc >> 8) as u8 ^ chunk[0];
        let low = crc as u8 ^ chunk[1];
        let mut value = CRC16[15][high as usize] ^ CRC16[14][low as usize];
        for (index, &byte) in chunk[2..].iter().enumerate() {
            value ^= CRC16[13 - index][byte as usize];
        }
        crc = value;
    }
    for &byte in chunks.remainder() {
        crc = (crc << 8) ^ CRC16[0][((crc >> 8) as u8 ^ byte) as usize];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc16_bitwise(data: &[u8]) -> u16 {
        let mut crc = 0u16;
        for &byte in data {
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
            }
        }
        crc
    }

    #[test]
    fn match_the_reference_check_values() {
        // Valeurs de contrôle « 123456789 » : CRC-8/SMBUS = 0xF4, CRC-16/UMTS (BUYPASS) = 0xFEE8.
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
    }

    #[test]
    fn sliced_crc16_matches_the_bitwise_definition() {
        let data: Vec<u8> = (0..1000u32).map(|value| (value * 31 + 7) as u8).collect();
        for length in [0, 1, 7, 8, 9, 63, 64, 65, 999] {
            assert_eq!(crc16(&data[..length]), crc16_bitwise(&data[..length]));
        }
    }
}
