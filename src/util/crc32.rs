//! CRC-32 IEEE 802.3 réfléchi (polynôme 0xEDB88320), celui de ZIP : trames APE et TTA.
//! Quatre tables (« slicing-by-4 ») : un mot de 32 bits par itération.

const fn crc_tables() -> [[u32; 256]; 4] {
    let mut tables = [[0u32; 256]; 4];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            bit += 1;
        }
        tables[0][index] = crc;
        index += 1;
    }
    let mut index = 0;
    while index < 256 {
        let mut table = 1;
        while table < 4 {
            let previous = tables[table - 1][index];
            tables[table][index] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            table += 1;
        }
        index += 1;
    }
    tables
}

static TABLES: [[u32; 256]; 4] = crc_tables();

/// Ajoute un octet à l'état (sans inversion finale).
#[inline(always)]
pub(crate) fn crc_byte(crc: u32, byte: u8) -> u32 {
    (crc >> 8) ^ TABLES[0][((crc ^ u32::from(byte)) & 0xFF) as usize]
}

/// Ajoute quatre octets, dans l'ordre du petit-boutiste de `word`.
#[inline(always)]
pub(crate) fn crc_word(crc: u32, word: u32) -> u32 {
    let value = crc ^ word;
    TABLES[3][(value & 0xFF) as usize]
        ^ TABLES[2][((value >> 8) & 0xFF) as usize]
        ^ TABLES[1][((value >> 16) & 0xFF) as usize]
        ^ TABLES[0][(value >> 24) as usize]
}

/// CRC-32 complet d'une tranche (état initial et inversion finale compris).
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let (words, rest) = data.as_chunks::<4>();
    let mut crc = words.iter().fold(u32::MAX, |crc, word| crc_word(crc, u32::from_le_bytes(*word)));
    for &byte in rest {
        crc = crc_byte(crc, byte);
    }
    !crc
}
