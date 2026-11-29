//! CRC-32 des pages Ogg (RFC 3533) : polynôme 0x04C11DB7, sans réflexion, valeur initiale nulle.

const POLYNOMIAL: u32 = 0x04C1_1DB7;

/// Tables « slicing-by-16 » : `TABLES[k][x]` est le CRC de l'octet x suivi de k octets nuls.
/// Seize octets par tour de boucle, 16 Kio de tables.
static TABLES: [[u32; 256]; 16] = build_tables();

const fn build_tables() -> [[u32; 256]; 16] {
    let mut tables = [[0u32; 256]; 16];
    let mut index = 0;
    while index < 256 {
        let mut value = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 0x8000_0000 != 0 {
                (value << 1) ^ POLYNOMIAL
            } else {
                value << 1
            };
            bit += 1;
        }
        tables[0][index] = value;
        index += 1;
    }
    let mut table = 1;
    while table < 16 {
        let mut index = 0;
        while index < 256 {
            let previous = tables[table - 1][index];
            tables[table][index] = (previous << 8) ^ tables[0][(previous >> 24) as usize];
            index += 1;
        }
        table += 1;
    }
    tables
}

/// Poursuit le calcul de `crc` sur `bytes`.
pub(crate) fn ogg_crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    let mut chunks = bytes.chunks_exact(16);
    for chunk in &mut chunks {
        // Le registre se combine aux quatre premiers octets ; chaque octet j agit comme
        // lui-même suivi de 15 - j octets nuls.
        let head = crc ^ u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let mut value = TABLES[15][(head >> 24) as usize]
            ^ TABLES[14][((head >> 16) & 0xFF) as usize]
            ^ TABLES[13][((head >> 8) & 0xFF) as usize]
            ^ TABLES[12][(head & 0xFF) as usize];
        for (position, &byte) in chunk[4..].iter().enumerate() {
            value ^= TABLES[11 - position][usize::from(byte)];
        }
        crc = value;
    }
    for &byte in chunks.remainder() {
        crc = (crc << 8) ^ TABLES[0][((crc >> 24) ^ u32::from(byte)) as usize];
    }
    crc
}

pub(crate) fn ogg_crc32(bytes: &[u8]) -> u32 {
    ogg_crc32_update(0, bytes)
}
