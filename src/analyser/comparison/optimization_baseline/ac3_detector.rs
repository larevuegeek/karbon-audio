// Référence v1 du 20 octobre 2026, avant optimisation. Ne pas modifier.
//! AC-3 brut : en-tête plausible puis confirmation de trois en-têtes successifs.
//! E-AC-3, CRC, contenu audio et transports encapsulés ne sont pas validés.
use crate::source::format::{AudioFileFormat, AudioFormatResult};

pub(super) fn has_ac3_sync(header: &[u8]) -> bool {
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

pub(super) fn detect_ac3_format(header: &[u8]) -> AudioFormatResult {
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

pub(super) fn has_ac3_frame_sequence(window: &[u8]) -> bool {
    let Some(reference) = frame_hint(window) else {
        return false;
    };
    let mut position = 0usize;
    for _ in 0..2 {
        let Some(current) = window.get(position..).and_then(frame_hint) else {
            return false;
        };
        let Some(next) = position.checked_add(current.length) else {
            return false;
        };
        position = next;
        let Some(following) = window.get(position..).and_then(frame_hint) else {
            return false;
        };
        if following.sample_rate != reference.sample_rate
            || following.bitstream_id != reference.bitstream_id
            || following.little != reference.little
        {
            return false;
        }
    }
    true
}
