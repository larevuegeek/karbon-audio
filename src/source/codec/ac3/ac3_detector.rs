//! AC-3 brut : en-tête plausible puis confirmation de trois en-têtes successifs.
//! E-AC-3 brut : jamais sur un seul en-tête, seulement sur trois trames successives.
//! Rafales IEC 61937 (SPDIF) dans du PCM 16 bits : préambule puis mot de synchro AC-3.
//! CRC et contenu audio ne sont pas validés ici.
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};

pub(crate) fn has_ac3_sync(header: &[u8]) -> bool {
    header.starts_with(&[0x0B, 0x77]) || header.starts_with(&[0x77, 0x0B])
}

struct FrameHint {
    length: usize,
    sample_rate: u32,
    bitstream_id: u8,
    little: bool,
}

fn frame_hint(header: &[u8]) -> Option<FrameHint> {
    if !has_ac3_sync(header) {
        return None;
    }
    let mut bytes: [u8; 8] = header.get(..8)?.try_into().ok()?;
    let little = bytes[0] == 0x77;
    if little {
        for pair in bytes.chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
    }
    let frequency_code = bytes[4] >> 6;
    let size_code = bytes[4] & 0x3F;
    let bitstream_id = bytes[5] >> 3;
    // bsid 11..16 appartient à E-AC-3, dont le layout de taille est différent.
    if frequency_code == 3 || size_code > 37 || bitstream_id > 10 {
        return None;
    }
    const RATES: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let bitrate = RATES[usize::from(size_code >> 1)];
    let length = match frequency_code {
        0 => bitrate * 4,
        1 => 2 * (bitrate * 320 / 147 + usize::from(size_code & 1)),
        _ => bitrate * 6,
    };
    let sample_rate =
        [48_000, 44_100, 32_000][usize::from(frequency_code)] >> bitstream_id.saturating_sub(8);
    Some(FrameHint {
        length,
        sample_rate,
        bitstream_id,
        little,
    })
}

pub(crate) fn detect_ac3_format(header: &[u8]) -> AudioFormatResult {
    if !has_ac3_sync(header) {
        return AudioFormatResult::Unknown;
    }
    if header.len() < 8 {
        return AudioFormatResult::NeedMoreData { minimum_len: 8 };
    }
    if frame_hint(header).is_some() {
        AudioFormatResult::Candidate(AudioFileFormat::Ac3)
    } else {
        AudioFormatResult::Unknown
    }
}

pub(crate) fn has_ac3_frame_sequence(window: &[u8]) -> bool {
    let Some(reference) = frame_hint(window) else {
        return false;
    };
    let expected = (
        reference.sample_rate,
        reference.bitstream_id,
        reference.little,
    );
    let mut current = reference;
    let mut position = 0usize;
    for _ in 0..2 {
        let Some(next) = position.checked_add(current.length) else {
            return false;
        };
        position = next;
        let Some(following) = window.get(position..).and_then(frame_hint) else {
            return false;
        };
        if (
            following.sample_rate,
            following.bitstream_id,
            following.little,
        ) != expected
        {
            return false;
        }
        current = following;
    }
    true
}

/// Taille et fréquence d'une trame E-AC-3 (bsid 11 à 16), ordre d'octets normal ou inversé.
fn eac3_hint(header: &[u8]) -> Option<(usize, u8, bool)> {
    if !has_ac3_sync(header) {
        return None;
    }
    let mut bytes: [u8; 6] = header.get(..6)?.try_into().ok()?;
    let little = bytes[0] == 0x77;
    if little {
        for pair in bytes.chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
    }
    let bsid = bytes[5] >> 3;
    let stream_type = bytes[2] >> 6;
    let words = ((usize::from(bytes[2] & 7) << 8) | usize::from(bytes[3])) + 1;
    let rate = bytes[4] >> 6;
    // fscod = 3 : fscod2 (fréquences réduites), dont la valeur 3 est réservée.
    if !(11..=16).contains(&bsid) || stream_type == 3 || words < 4 || (rate == 3 && bytes[4] >> 4 == 0xF) {
        return None;
    }
    Some((words * 2, bytes[4] >> 4, little))
}

/// Trois trames E-AC-3 successives, de même fréquence et même ordre d'octets, dès le début.
pub(crate) fn has_eac3_frame_sequence(window: &[u8]) -> bool {
    let Some(first) = eac3_hint(window) else {
        return false;
    };
    let mut position = 0usize;
    let mut current = first;
    for _ in 0..2 {
        position += current.0;
        let Some(next) = window.get(position..).and_then(eac3_hint) else {
            return false;
        };
        // Les sous-flux dépendants partagent la fréquence (bits fscod / fscod2).
        if next.2 != first.2 || (next.1 >> 2) != (first.1 >> 2) {
            return false;
        }
        current = next;
    }
    true
}

/// Codec porté par des rafales IEC 61937 au début des données d'un WAVE PCM 16 bits
/// stéréo : préambule Pa Pb (F872 4E1F en mots little-endian), type 1 (AC-3) ou 21
/// (E-AC-3), puis mot de synchronisation AC-3 inversé.
pub(crate) fn spdif_codec(data: &[u8]) -> Option<AudioCodec> {
    const PREAMBLE: [u8; 4] = [0x72, 0xF8, 0x1F, 0x4E];
    let mut position = 0;
    while position + 10 <= data.len() {
        if data[position..position + 4] == PREAMBLE {
            let kind = data[position + 4] & 0x1F;
            if data[position + 8..position + 10] == [0x77, 0x0B] {
                return match kind {
                    1 => Some(AudioCodec::Ac3),
                    21 => Some(AudioCodec::Eac3),
                    _ => None,
                };
            }
        }
        position += 2;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyser::read_audio_analysis_from;
    use std::io::Cursor;

    const EAC3: &[u8] = include_bytes!("../../../decoder/ac3/ac3_fixture_51.eac3");
    const AC3: &[u8] = include_bytes!("../../../decoder/ac3/ac3_fixture_stereo.ac3");

    #[test]
    fn detects_raw_eac3_only_from_three_consecutive_frames() {
        assert!(has_eac3_frame_sequence(EAC3));
        let swapped: Vec<u8> = EAC3.chunks(2).flat_map(|pair| [pair[1], pair[0]]).collect();
        assert!(has_eac3_frame_sequence(&swapped));
        assert!(!has_eac3_frame_sequence(&EAC3[..2 * 1536 + 4]));
        assert!(!has_eac3_frame_sequence(AC3));
        // Un seul en-tête E-AC-3 ne suffit pas à la sonde de 16 octets.
        assert_eq!(detect_ac3_format(&EAC3[..16]), AudioFormatResult::Unknown);
        let analysis = read_audio_analysis_from(Cursor::new(EAC3)).unwrap();
        assert_eq!(analysis.format, AudioFormatResult::Detected(AudioFileFormat::Eac3));
        assert_eq!(analysis.codec, AudioCodec::Eac3);
    }

    #[test]
    fn recognises_ac3_and_eac3_spdif_bursts() {
        let mut burst = vec![0u8; 64];
        burst[10..18].copy_from_slice(&[0x72, 0xF8, 0x1F, 0x4E, 0x01, 0x00, 0x00, 0x30]);
        burst[18..20].copy_from_slice(&[0x77, 0x0B]);
        assert_eq!(spdif_codec(&burst), Some(AudioCodec::Ac3));
        burst[14] = 21;
        assert_eq!(spdif_codec(&burst), Some(AudioCodec::Eac3));
        burst[14] = 11; // DTS
        assert_eq!(spdif_codec(&burst), None);
        assert_eq!(spdif_codec(&burst[..12]), None);
    }

    #[test]
    fn computes_sizes_at_48_44_and_32_khz_including_half_rate_bsid() {
        for (code, bsid, expected_size, rate) in [
            (0x1E, 8, 1792, 48_000),
            (0x40, 8, 138, 44_100),
            (0x41, 8, 140, 44_100),
            (0xA4, 8, 3840, 32_000),
            (0x1E, 9, 1792, 24_000),
            (0x1E, 10, 1792, 12_000),
        ] {
            let hint = frame_hint(&[0x0B, 0x77, 0, 0, code, bsid << 3, 0xE0, 0]).unwrap();
            assert_eq!((hint.length, hint.sample_rate), (expected_size, rate));
        }
    }
}
