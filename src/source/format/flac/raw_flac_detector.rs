//! FLAC sans en-tête natif : flux qui commence directement par une trame (capture d'un flux
//! en direct, fichier tronqué au début). Sans signature `fLaC`, on exige deux en-têtes de trame
//! consécutifs valides (CRC-8 juste), aux paramètres explicites et cohérents, et dont les
//! numéros se suivent : une fausse synchronisation dans d'autres données n'y résiste pas.

use crate::decoder::flac::{FrameHeader, has_frame_sync, parse_frame_header};

fn explicit(header: &FrameHeader) -> bool {
    header.sample_rate.is_some() && header.bits_per_sample.is_some()
}

fn follows(first: &FrameHeader, next: &FrameHeader) -> bool {
    let expected = if first.variable_block_size {
        first.number + u64::from(first.block_size)
    } else {
        first.number + 1
    };
    next.variable_block_size == first.variable_block_size
        && next.sample_rate == first.sample_rate
        && next.bits_per_sample == first.bits_per_sample
        && next.channels.channels() == first.channels.channels()
        && next.number == expected
}

/// Position de la première trame d'une suite FLAC confirmée dans `window`.
pub(crate) fn find_raw_flac_frames(window: &[u8]) -> Option<usize> {
    let mut search = 0;
    while let Some(found) = window.get(search..)?.windows(2).position(has_frame_sync) {
        let start = search + found;
        search = start + 1;
        let Ok(first) = parse_frame_header(&window[start..]) else {
            continue;
        };
        if !explicit(&first) {
            continue;
        }
        // La trame suivante commence après au moins l'en-tête et un octet de sous-trame.
        let mut next = start + first.length + 1;
        while let Some(offset) = window.get(next..).and_then(|rest| rest.windows(2).position(has_frame_sync)) {
            let position = next + offset;
            if let Ok(header) = parse_frame_header(&window[position..]) {
                if follows(&first, &header) {
                    return Some(start);
                }
            }
            next = position + 1;
        }
    }
    None
}
