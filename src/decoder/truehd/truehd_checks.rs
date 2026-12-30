//! Parités et CRC du format (Dolby, « TrueHD high-level bitstream description », § 4).

/// x⁸ + x⁶ + x⁵ + x + 1 : données d'un sous-flux.
const SUBSTREAM_POLYNOMIAL: u32 = 0x163;
/// x⁸ + x⁴ + x³ + x² + 1 : en-tête de redémarrage.
const RESTART_POLYNOMIAL: u32 = 0x11D;
/// x¹⁶ + x⁵ + x³ + x² + 1 : synchronisation majeure.
const MAJOR_SYNC_POLYNOMIAL: u32 = 0x1002D;

/// Reste de `x^width · index` pour chaque index : avance le registre de huit bits.
const fn table(polynomial: u32, width: u32) -> [u16; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut register = (index as u32) << (width - 8);
        let mut bit = 0;
        while bit < 8 {
            register <<= 1;
            if register >> width != 0 {
                register ^= polynomial;
            }
            bit += 1;
        }
        table[index] = register as u16;
        index += 1;
    }
    table
}

static SUBSTREAM_TABLE: [u16; 256] = table(SUBSTREAM_POLYNOMIAL, 8);
static MAJOR_SYNC_TABLE: [u16; 256] = table(MAJOR_SYNC_POLYNOMIAL, 16);

/// Parité et CRC d'un segment de sous-flux.
pub(crate) fn substream(data: &[u8]) -> (u8, u8) {
    data.iter().fold((0xA9, 0xA2), |(parity, crc), &byte| {
        (parity ^ byte, SUBSTREAM_TABLE[crc as usize] as u8 ^ byte)
    })
}

pub(crate) fn major_sync(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc: u16, &byte| {
        (crc << 8 | u16::from(byte)) ^ MAJOR_SYNC_TABLE[usize::from(crc >> 8)]
    })
}

/// CRC des `count` bits d'un en-tête de redémarrage, lus à partir de `reader`.
pub(crate) fn restart_header(mut reader: super::truehd_bits::BitReader<'_>, count: usize) -> u8 {
    let mut crc = 0;
    for _ in 0..count {
        crc = crc << 1 | reader.read(1);
        if crc & 0x100 != 0 {
            crc ^= RESTART_POLYNOMIAL;
        }
    }
    crc as u8
}

/// Ou exclusif des demi-octets : 0xF pour un en-tête d'unité ou un répertoire intact.
pub(crate) fn nibbles(data: &[u8]) -> u8 {
    let all = data.iter().fold(0, |all, byte| all ^ byte);
    all >> 4 ^ all & 0xF
}
