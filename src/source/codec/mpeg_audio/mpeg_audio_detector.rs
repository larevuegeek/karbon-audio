//! Reconnaissance MPEG Audio par trois en-têtes cohérents dans une tranche bornée.
//! Aucun décodage audio ni lecture de fichier dans ce module.

use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};

/// Identifie le layer d'un en-tête plausible, sans confirmer les trames suivantes.
pub(crate) fn detect_mpeg_codec(header: &[u8]) -> AudioCodec {
    let Some(header) = header.get(..4) else {
        return AudioCodec::Unknown;
    };
    if detect_audio_format(header) != AudioFormatResult::Candidate(AudioFileFormat::MpegAudio) {
        return AudioCodec::Unknown;
    }

    // Les bits 2 et 1 du deuxième octet donnent le layer : 11, 10 ou 01.
    match (header[1] & 0x06) >> 1 {
        0b11 => AudioCodec::Mp1,
        0b10 => AudioCodec::Mp2,
        0b01 => AudioCodec::Mp3,
        _ => AudioCodec::Unknown,
    }
}

#[derive(Debug)]
pub(crate) struct FrameHint {
    pub(crate) version_bits: u8,
    pub(crate) layer: u8,
    pub(crate) bitrate: u32,
    pub(crate) sample_rate: u32,
    pub(crate) length: usize,
}

pub(crate) fn frame_hint(bytes: &[u8]) -> Option<FrameHint> {
    // La recherche fournit exactement quatre octets : ne pas reparcourir
    // tous les autres formats pour chaque candidat MPEG.
    let plausible = if bytes.len() == 4 {
        bytes[0] == 0xFF
            && bytes[1] & 0xE0 == 0xE0
            && bytes[1] & 0x18 != 0x08
            && bytes[1] & 0x06 != 0
            && bytes[2] & 0xF0 != 0xF0
            && bytes[2] & 0x0C != 0x0C
            && bytes[3] & 0x03 != 0x02
    } else {
        // Conserver aussi le comportement historique sur une tranche plus
        // longue, notamment la priorité d'une éventuelle box ftyp.
        detect_audio_format(bytes) == AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
    };
    if !plausible {
        return None;
    }

    let version_bits = (bytes[1] >> 3) & 3;
    let layer = 4 - ((bytes[1] >> 1) & 3);
    let bitrate_index = (bytes[2] >> 4) as usize;
    // Le free format reste candidat dans notre détecteur, mais sa longueur ne peut
    // pas être calculée avec ces tables. Cette recherche ne confirme pas ce cas.
    if bitrate_index == 0 {
        return None;
    }
    let rates = match (version_bits == 3, layer) {
        (true, 1) => [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        (true, 2) => [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        (true, _) => [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        (false, 1) => [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        (false, _) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    };
    let bitrate = rates[bitrate_index] * 1000;
    let divisor = match version_bits {
        3 => 1,
        2 => 2,
        _ => 4,
    };
    let sample_rate = [44_100, 48_000, 32_000][((bytes[2] >> 2) & 3) as usize] / divisor;
    let padding = u32::from((bytes[2] >> 1) & 1);
    // Layer I : slots de 4 octets. Layers II/III : slots d'un octet.
    // Longueur totale, y compris les 4 octets de l'en-tête.
    let length = match layer {
        1 => (12 * bitrate / sample_rate + padding) * 4,
        3 if version_bits != 3 => 72 * bitrate / sample_rate + padding,
        _ => 144 * bitrate / sample_rate + padding,
    } as usize;

    Some(FrameHint {
        version_bits,
        layer,
        bitrate,
        sample_rate,
        length,
    })
}

pub(crate) fn three_headers(window: &[u8], first: usize) -> Option<[usize; 3]> {
    let reference = frame_hint(window.get(first..first.checked_add(4)?)?)?;
    let expected = (
        reference.version_bits,
        reference.layer,
        reference.sample_rate,
    );
    let mut current = reference;
    let mut positions = [first; 3];
    let mut position = first;
    for next in positions.iter_mut().skip(1) {
        position = position.checked_add(current.length)?;
        let following = frame_hint(window.get(position..position.checked_add(4)?)?)?;
        if (
            following.version_bits,
            following.layer,
            following.sample_rate,
        ) != expected
        {
            return None;
        }
        // Le débit et le padding peuvent varier entre deux trames (VBR).
        *next = position;
        current = following;
    }
    Some(positions)
}

/// Cherche la première suite de trois en-têtes aux positions annoncées.
/// La cohérence des en-têtes ne valide pas le contenu des trames ni leur CRC.
pub(crate) fn find_mpeg_frame_sequence(window: &[u8]) -> Option<[usize; 3]> {
    for (index, header) in window.windows(4).enumerate() {
        // Les positions sans synchronisation ne nécessitent aucun calcul de trame.
        if header[0] == 0xFF && header[1] & 0xE0 == 0xE0 {
            if let Some(positions) = three_headers(window, index) {
                return Some(positions);
            }
        }
    }
    None
}

/// Indice conservateur de texte UTF-16LE, utilisé seulement après une recherche
/// MPEG infructueuse. FF FE seul reste un en-tête MPEG potentiellement valide.
pub(crate) fn looks_like_utf16le_text(window: &[u8]) -> bool {
    if !window.starts_with(&[0xFF, 0xFE]) {
        return false;
    }
    let mut units: Vec<_> = window[2..]
        .chunks_exact(2)
        .take(256)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    if units.len() < 6 {
        return false;
    }
    // La fenêtre peut couper une paire de substitution UTF-16.
    if units
        .last()
        .is_some_and(|value| (0xD800..=0xDBFF).contains(value))
    {
        units.pop();
    }
    if units.iter().filter(|&&value| value <= 0xFF).count() * 4 < units.len() * 3 {
        return false;
    }
    char::decode_utf16(units)
        .all(|item| item.is_ok_and(|ch| !ch.is_control() || matches!(ch, '\t' | '\r' | '\n')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interprets_the_isolated_header_from_sofa() {
        let hint = frame_hint(&[0xFF, 0xFF, 0x8A, 0x38]).unwrap();
        assert_eq!(
            (hint.layer, hint.bitrate, hint.sample_rate, hint.length),
            (1, 256_000, 32_000, 388)
        );
    }

    #[test]
    fn rejects_an_isolated_header_and_finds_a_later_vbr_sequence() {
        let mut window = vec![0; 2000];
        window[..4].copy_from_slice(&[0xFF, 0xFF, 0x8A, 0x38]);
        window[500..504].copy_from_slice(&[0xFF, 0xFB, 0x90, 0]);
        window[917..921].copy_from_slice(&[0xFF, 0xFB, 0xA2, 0]);
        window[1440..1444].copy_from_slice(&[0xFF, 0xFB, 0x90, 0]);
        assert!(three_headers(&window, 0).is_none());
        assert_eq!(three_headers(&window, 500), Some([500, 917, 1440]));
        assert!(three_headers(&window[..1443], 500).is_none());
        window[919] = 0xA6; // Une fréquence différente rompt la cohérence.
        assert!(three_headers(&window, 500).is_none());
    }

    #[test]
    fn computes_low_version_lengths_without_treating_free_format_as_invalid_audio() {
        let hint = frame_hint(&[0xFF, 0xF3, 0x80, 0]).unwrap();
        assert_eq!(
            (hint.layer, hint.sample_rate, hint.length),
            (3, 22_050, 208)
        );
        let hint = frame_hint(&[0xFF, 0xE3, 0x80, 0]).unwrap();
        assert_eq!((hint.sample_rate, hint.length), (11_025, 417));
        let free = [0xFF, 0xFB, 0, 0];
        assert_eq!(
            detect_audio_format(&free),
            AudioFormatResult::Candidate(AudioFileFormat::MpegAudio)
        );
        assert!(frame_hint(&free).is_none());
    }
}
