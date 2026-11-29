//! Synchronisation DTS Core commune à la sonde et au décodeur : emballage du flux (mots de
//! 16 ou 14 bits, gros ou petit-boutiste), taille des trames et suite de trames cohérente.
//! Un DTS-CD est un flux 14 bits petit-boutiste rangé dans un WAVE PCM 16 bits stéréo.

/// Emballage des mots du flux dans le conteneur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DtsPacking {
    /// Mots de 16 bits gros-boutistes : la forme normalisée, lue par le décodeur.
    Be16,
    Le16,
    /// Mots de 16 bits dont seuls les 14 bits de poids faible portent le flux.
    Be14,
    Le14,
}

impl DtsPacking {
    /// Emballage désigné par un mot de synchronisation Core en tête de `bytes`.
    pub(crate) fn from_sync(bytes: &[u8]) -> Option<Self> {
        match bytes.get(..4)? {
            [0x7F, 0xFE, 0x80, 0x01] => Some(Self::Be16),
            [0xFE, 0x7F, 0x01, 0x80] => Some(Self::Le16),
            [0x1F, 0xFF, 0xE8, 0x00] => Some(Self::Be14),
            [0xFF, 0x1F, 0x00, 0xE8] => Some(Self::Le14),
            _ => None,
        }
    }

    pub(crate) fn is_14bit(self) -> bool {
        matches!(self, Self::Be14 | Self::Le14)
    }

    fn is_little_endian(self) -> bool {
        matches!(self, Self::Le16 | Self::Le14)
    }

    /// Octets du conteneur qui portent `stream_len` octets du flux normalisé : mots entiers,
    /// sauf en 16 bits gros-boutiste où une trame de taille impaire est suivie directement de
    /// la suivante (flux DTS 96/24 ou ES bruts).
    pub(crate) fn container_len(self, stream_len: usize) -> usize {
        match self {
            Self::Be16 => stream_len,
            Self::Le16 => stream_len.div_ceil(2) * 2,
            Self::Be14 | Self::Le14 => (stream_len * 8).div_ceil(14) * 2,
        }
    }

    /// Convertit `input` (octets du conteneur) en flux 16 bits gros-boutiste dans `output`.
    /// Renvoie le nombre d'octets écrits, borné par la taille de `output`.
    pub(crate) fn normalize(self, input: &[u8], output: &mut [u8]) -> usize {
        let little = self.is_little_endian();
        if !self.is_14bit() {
            let count = (input.len() & !1).min(output.len() & !1);
            if little {
                for (pair, out) in input[..count]
                    .chunks_exact(2)
                    .zip(output[..count].chunks_exact_mut(2))
                {
                    out[0] = pair[1];
                    out[1] = pair[0];
                }
            } else {
                output[..count].copy_from_slice(&input[..count]);
            }
            return count;
        }
        // Quatre mots de 14 bits forment exactement sept octets.
        let mut written = 0;
        let mut words = input.chunks_exact(8);
        for group in &mut words {
            if written + 7 > output.len() {
                break;
            }
            let mut packed = 0u64;
            for pair in group.chunks_exact(2) {
                let word = if little {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                };
                packed = (packed << 14) | u64::from(word & 0x3FFF);
            }
            output[written..written + 7].copy_from_slice(&(packed << 8).to_be_bytes()[..7]);
            written += 7;
        }
        // Reste : mots isolés, octets complets seulement.
        let consumed = (written / 7) * 8;
        let mut cache = 0u64;
        let mut available = 0u32;
        for pair in input[consumed..].chunks_exact(2) {
            let word = if little {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            };
            cache = (cache << 14) | u64::from(word & 0x3FFF);
            available += 14;
            while available >= 8 {
                if written == output.len() {
                    return written;
                }
                available -= 8;
                output[written] = (cache >> available) as u8;
                written += 1;
            }
        }
        written
    }
}

/// Caractéristiques d'une trame Core lues dans l'en-tête, pour la synchronisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DtsFrameInfo {
    pub packing: DtsPacking,
    /// Taille de la trame dans le conteneur, en octets.
    pub container_len: usize,
    /// Échantillons par canal de la trame.
    pub samples: u32,
    pub sample_rate: u32,
}

/// Fréquences du Core (tableau 5-5) ; 0 : code invalide.
pub(crate) const DTS_SAMPLE_RATES: [u32; 16] = [
    0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000, 48_000, 0, 0,
];

fn bits(header: &[u8], start: usize, count: usize) -> u32 {
    (start..start + count).fold(0, |value, bit| {
        (value << 1) | u32::from((header[bit / 8] >> (7 - bit % 8)) & 1)
    })
}

/// En-tête Core plausible en tête de `bytes` (au moins 24 octets du conteneur) : mêmes
/// contrôles que le décodeur, trame normale de blocs entiers de sous-sous-trames.
pub(crate) fn read_dts_frame_info(bytes: &[u8]) -> Option<DtsFrameInfo> {
    let packing = DtsPacking::from_sync(bytes)?;
    let mut header = [0u8; 18];
    if packing.normalize(bytes.get(..24)?, &mut header) < 18 {
        return None;
    }
    // Positions après les 32 bits de synchro : SHORT 33, CPF 38, NBLKS 39, FSIZE 46,
    // AMODE 60, SFREQ 66, bit réservé 75, LFF 85, puis PCMR après l'éventuel HCRC.
    let crc = bits(&header, 38, 1) as usize;
    let blocks = bits(&header, 39, 7) + 1;
    let frame_len = bits(&header, 46, 14) as usize + 1;
    let sample_rate = DTS_SAMPLE_RATES[bits(&header, 66, 4) as usize];
    let pcm_resolution = bits(&header, 95 + 16 * crc, 3);
    let valid = bits(&header, 33, 5) == 31
        && blocks.is_multiple_of(8)
        && frame_len >= 96
        && bits(&header, 60, 6) < 10
        && sample_rate != 0
        && bits(&header, 75, 1) == 0
        && bits(&header, 85, 2) != 3
        && !matches!(pcm_resolution, 4 | 7);
    valid.then(|| DtsFrameInfo {
        packing,
        container_len: packing.container_len(frame_len),
        samples: blocks * 32,
        sample_rate,
    })
}

/// Synchronisation du sous-flux d'extension DTS-HD (7.5.2), toujours en 16 bits gros-boutiste.
pub(crate) const DTS_EXSS_SYNC: [u8; 4] = [0x64, 0x58, 0x20, 0x25];

/// Taille d'un sous-flux d'extension commençant en tête de `bytes` : en-tête de 8 ou 12 bits
/// et taille de 16 ou 20 bits selon `bHeaderSizeType`, après UserDefinedBits et nExtSSIndex.
pub(crate) fn dts_extension_substream_size(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(&DTS_EXSS_SYNC) {
        return None;
    }
    let word = u64::from_be_bytes(bytes.get(4..12)?.try_into().ok()?);
    let wide = (word >> 53) & 1 == 1;
    let size = if wide {
        ((word >> 21) & 0xF_FFFF) + 1
    } else {
        ((word >> 29) & 0xFFFF) + 1
    };
    (size >= 16).then_some(size as usize)
}

/// Recherche d'une suite de trames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DtsSequence {
    /// Première trame d'une suite confirmée : position et emballage.
    Found {
        offset: usize,
        packing: DtsPacking,
    },
    /// Une trame plausible attend sa confirmation au-delà de la fenêtre : `len` octets suffisent.
    NeedMoreData {
        len: usize,
    },
    Absent,
}

/// Trames successives exigées, comme la sonde de référence qui veut plus de trois marqueurs.
pub(crate) const DTS_SEQUENCE_FRAMES: usize = 4;
/// Bourrage nul toléré entre deux trames (DTS 16 bits rangé dans un WAVE à cadence fixe).
const MAX_PADDING: usize = 4096;

/// Cherche, parmi les `search_len` premiers octets de `window`, une trame suivie
/// d'au moins trois autres de même emballage, fréquence et durée, contiguës ou séparées par
/// des zéros.
pub(crate) fn find_dts_frame_sequence(window: &[u8], search_len: usize) -> DtsSequence {
    let mut needed = None;
    let limit = search_len.min(window.len());
    let mut start = 0;
    while start < limit {
        if let Some(first) = window.get(start..).and_then(read_dts_frame_info) {
            match confirm(window, start, first) {
                Ok(()) => {
                    return DtsSequence::Found {
                        offset: start,
                        packing: first.packing,
                    };
                }
                Err(Some(len)) => {
                    needed.get_or_insert(len);
                }
                Err(None) => {}
            }
        }
        start += 1;
    }
    needed.map_or(DtsSequence::Absent, |len| DtsSequence::NeedMoreData { len })
}

/// `Err(Some(len))` : la fenêtre s'arrête avant la fin de la suite, qui tiendrait dans `len`.
fn confirm(window: &[u8], start: usize, first: DtsFrameInfo) -> Result<(), Option<usize>> {
    let mut position = start;
    let mut current = first;
    for _ in 1..DTS_SEQUENCE_FRAMES {
        position += current.container_len;
        let mut odd = current.container_len % 2 == 1;
        let padding_end = position + MAX_PADDING;
        loop {
            match window.get(position..position + 2) {
                None => {
                    // Estimation : les trames restantes ont la taille de la première.
                    return Err(Some(
                        position + DTS_SEQUENCE_FRAMES * first.container_len + 24,
                    ));
                }
                Some([0, 0]) if position < padding_end => position += 2,
                // Octet de bourrage après une trame de taille impaire.
                Some([0, _]) if odd => {
                    position += 1;
                    odd = false;
                }
                Some(_) => {
                    // Sous-flux d'extension intercalé (DTS-HD) : sauté d'après sa taille.
                    match (
                        first.packing,
                        dts_extension_substream_size(&window[position..]),
                    ) {
                        (DtsPacking::Be16, Some(size)) => position += size,
                        _ => break,
                    }
                }
            }
        }
        if window.len() < position + 24 {
            return Err(Some(
                position + DTS_SEQUENCE_FRAMES * first.container_len + 24,
            ));
        }
        let next = read_dts_frame_info(&window[position..]).ok_or(None)?;
        if next.packing != first.packing
            || next.sample_rate != first.sample_rate
            || next.samples != first.samples
        {
            return Err(None);
        }
        current = next;
    }
    Ok(())
}

/// Emballe un flux normalisé dans le conteneur demandé : construction de fichiers de test.
/// En 14 bits, les deux bits de poids fort de chaque mot prolongent le signe du bit 13 et le
/// dernier mot est complété par des zéros.
#[cfg(test)]
pub(crate) fn pack_dts_stream(stream: &[u8], packing: DtsPacking) -> Vec<u8> {
    let mut words = Vec::new();
    if packing.is_14bit() {
        let mut cache = 0u64;
        let mut available = 0;
        for &byte in stream {
            cache = (cache << 8) | u64::from(byte);
            available += 8;
            while available >= 14 {
                available -= 14;
                words.push(((cache >> available) & 0x3FFF) as u16);
            }
        }
        if available > 0 {
            words.push(((cache << (14 - available)) & 0x3FFF) as u16);
        }
    } else {
        words.extend(
            stream
                .chunks(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair.get(1).copied().unwrap_or(0)])),
        );
    }
    if packing.is_14bit() {
        for word in &mut words {
            *word = (((*word << 2) as i16) >> 2) as u16;
        }
    }
    words
        .iter()
        .flat_map(|word| match packing {
            DtsPacking::Be16 | DtsPacking::Be14 => word.to_be_bytes(),
            DtsPacking::Le16 | DtsPacking::Le14 => word.to_le_bytes(),
        })
        .collect()
}

#[cfg(test)]
#[path = "dts_sync_tests.rs"]
mod tests;
