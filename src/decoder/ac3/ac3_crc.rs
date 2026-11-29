//! CRC des trames (A/52 § 6.10.1) : polynôme x^16 + x^15 + x^2 + 1, registre à zéro, bits
//! MSB d'abord. Une zone saine (mot CRC compris) laisse le registre à zéro.

const fn crc_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = (byte as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
}

const TABLE: [u16; 256] = crc_table();

pub(super) fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |crc, &byte| {
        (crc << 8) ^ TABLE[usize::from((crc >> 8) as u8 ^ byte)]
    })
}

/// Vérifie les CRC d'une trame complète (mot de synchro compris). AC-3 : crc1 sur les 5/8
/// premiers, crc2 sur l'ensemble ; E-AC-3 : un seul CRC sur toute la trame.
pub(super) fn frame_crc_ok(frame: &[u8], eac3: bool) -> bool {
    if frame.len() < 6 {
        return false;
    }
    if eac3 {
        return crc16(&frame[2..]) == 0;
    }
    // crc1 laisse le registre à zéro aux 5/8 : la suite se vérifie alors depuis zéro, en
    // une seule passe sur la trame.
    let words = frame.len() / 2;
    let five_eighths = (((words >> 1) + (words >> 3)) * 2).clamp(2, frame.len());
    crc16(&frame[2..five_eighths]) == 0 && crc16(&frame[five_eighths..]) == 0
}

#[cfg(test)]
#[path = "ac3_crc_tests.rs"]
mod tests;
