//! Paquets Opus (RFC 6716, section 3) : octet TOC, découpage en trames (codes 0 à 3),
//! bourrage, et forme auto-délimitée des flux multiples (annexe B).

/// Mode de codage d'une trame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpusMode {
    Silk,
    Hybrid,
    Celt,
}

/// Bande passante codée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OpusBandwidth {
    Narrow,
    Medium,
    Wide,
    SuperWide,
    Full,
}

/// Configuration portée par l'octet TOC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpusToc {
    pub mode: OpusMode,
    pub bandwidth: OpusBandwidth,
    /// Durée d'une trame en échantillons à 48 kHz.
    pub frame_size: usize,
    pub stereo: bool,
}

impl OpusToc {
    pub(crate) fn parse(toc: u8) -> Self {
        let config = toc >> 3;
        let (mode, bandwidth, frame_size) = match config {
            0..=11 => {
                let bandwidth =
                    [OpusBandwidth::Narrow, OpusBandwidth::Medium, OpusBandwidth::Wide][usize::from(config / 4)];
                (OpusMode::Silk, bandwidth, [480, 960, 1920, 2880][usize::from(config % 4)])
            }
            12..=15 => {
                let bandwidth = if config < 14 { OpusBandwidth::SuperWide } else { OpusBandwidth::Full };
                (OpusMode::Hybrid, bandwidth, [480, 960][usize::from(config % 2)])
            }
            _ => {
                let bandwidth =
                    [OpusBandwidth::Narrow, OpusBandwidth::Wide, OpusBandwidth::SuperWide, OpusBandwidth::Full]
                        [usize::from((config - 16) / 4)];
                (OpusMode::Celt, bandwidth, [120, 240, 480, 960][usize::from(config % 4)])
            }
        };
        Self { mode, bandwidth, frame_size, stereo: toc & 0x04 != 0 }
    }
}

/// Trames d'un paquet : positions dans le paquet.
pub(crate) struct OpusFrames {
    pub count: usize,
    pub offsets: [usize; 48],
    pub sizes: [usize; 48],
    /// Octets consommés (fin de la dernière trame), utile en forme auto-délimitée.
    pub packet_len: usize,
}

/// Taille de trame codée sur un ou deux octets.
fn parse_size(data: &[u8]) -> Option<(usize, usize)> {
    match data {
        [] => None,
        [first, ..] if *first < 252 => Some((usize::from(*first), 1)),
        [first, second, ..] => Some((4 * usize::from(*second) + usize::from(*first), 2)),
        _ => None,
    }
}

/// Octets restants hors bourrage.
fn remaining(packet: &[u8], position: usize, len: isize) -> Option<&[u8]> {
    packet.get(position..)?.get(..usize::try_from(len).ok()?)
}

/// Découpe un paquet (`opus_packet_parse_impl`). `None` si le paquet est invalide.
pub(crate) fn parse_packet(packet: &[u8], self_delimited: bool) -> Option<OpusFrames> {
    let (&toc_byte, _) = packet.split_first()?;
    let toc = OpusToc::parse(toc_byte);
    let mut frames = OpusFrames { count: 0, offsets: [0; 48], sizes: [0; 48], packet_len: 0 };
    let mut position = 1usize;
    let mut len = packet.len() as isize - 1;
    let mut last_size = len;
    let mut cbr = false;
    let count;
    match toc_byte & 3 {
        0 => count = 1,
        1 => {
            count = 2;
            cbr = true;
            if !self_delimited {
                if len & 1 != 0 {
                    return None;
                }
                last_size = len / 2;
                frames.sizes[0] = last_size as usize;
            }
        }
        2 => {
            count = 2;
            let (size, bytes) = parse_size(remaining(packet, position, len)?)?;
            len -= bytes as isize;
            if size as isize > len {
                return None;
            }
            frames.sizes[0] = size;
            position += bytes;
            last_size = len - size as isize;
        }
        _ => {
            if len < 1 {
                return None;
            }
            let header = packet[position];
            position += 1;
            count = usize::from(header & 0x3F);
            if count == 0 || toc.frame_size * count > 5760 {
                return None;
            }
            len -= 1;
            if header & 0x40 != 0 {
                loop {
                    if len <= 0 {
                        return None;
                    }
                    let padding = packet[position];
                    position += 1;
                    len -= 1;
                    len -= if padding == 255 { 254 } else { isize::from(padding) };
                    if padding != 255 {
                        break;
                    }
                }
            }
            if len < 0 {
                return None;
            }
            cbr = header & 0x80 == 0;
            if !cbr {
                last_size = len;
                for size in frames.sizes.iter_mut().take(count - 1) {
                    let (value, bytes) = parse_size(remaining(packet, position, len)?)?;
                    len -= bytes as isize;
                    if value as isize > len {
                        return None;
                    }
                    *size = value;
                    position += bytes;
                    last_size -= (bytes + value) as isize;
                }
                if last_size < 0 {
                    return None;
                }
            } else if !self_delimited {
                last_size = len / count as isize;
                if last_size * count as isize != len {
                    return None;
                }
                for size in frames.sizes.iter_mut().take(count - 1) {
                    *size = last_size as usize;
                }
            }
        }
    }
    if self_delimited {
        let (size, bytes) = parse_size(remaining(packet, position, len)?)?;
        len -= bytes as isize;
        if size as isize > len {
            return None;
        }
        position += bytes;
        if cbr {
            if (size * count) as isize > len {
                return None;
            }
            for value in frames.sizes.iter_mut().take(count - 1) {
                *value = size;
            }
        } else if size as isize > last_size {
            return None;
        }
        frames.sizes[count - 1] = size;
    } else {
        if last_size > 1275 {
            return None;
        }
        frames.sizes[count - 1] = last_size as usize;
    }
    for index in 0..count {
        frames.offsets[index] = position;
        position += frames.sizes[index];
    }
    if position > packet.len() {
        return None;
    }
    frames.count = count;
    frames.packet_len = position;
    Some(frames)
}

/// Durée d'un paquet en échantillons à 48 kHz, sans le décoder (0 si invalide).
pub(crate) fn packet_duration(packet: &[u8]) -> usize {
    let Some(&toc) = packet.first() else {
        return 0;
    };
    let frame_size = OpusToc::parse(toc).frame_size;
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => match packet.get(1) {
            Some(header) => usize::from(header & 0x3F),
            None => return 0,
        },
    };
    if frame_size * count > 5760 { 0 } else { frame_size * count }
}

#[cfg(test)]
#[path = "opus_packet_tests.rs"]
mod tests;
