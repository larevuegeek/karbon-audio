//! Haut-parleurs DTS : bits des masques de l'XXCh, de l'EXSS et de l'XLL (tableau 6-22), et
//! ordre de sortie WAVE. Deux haut-parleurs DTS de même position WAVE (Ls et Lss…) gardent le
//! premier, comme le décodeur de référence.

pub(super) const SPEAKER_C: usize = 0;
pub(super) const SPEAKER_L: usize = 1;
pub(super) const SPEAKER_R: usize = 2;
pub(super) const SPEAKER_LS: usize = 3;
pub(super) const SPEAKER_RS: usize = 4;
pub(super) const SPEAKER_LFE1: usize = 5;
pub(super) const SPEAKER_CS: usize = 6;
pub(super) const SPEAKER_LSS: usize = 9;
pub(super) const SPEAKER_RSS: usize = 10;
pub(super) const SPEAKER_LW: usize = 17;
pub(super) const SPEAKER_RW: usize = 18;
pub(super) const SPEAKER_COUNT: usize = 28;

pub(super) const MASK_STEREO: u32 = (1 << SPEAKER_L) | (1 << SPEAKER_R);
const MASK_5POINT0: u32 = MASK_STEREO | (1 << SPEAKER_C) | (1 << SPEAKER_LS) | (1 << SPEAKER_RS);
const MASK_7POINT0_WIDE: u32 = MASK_5POINT0 | (1 << SPEAKER_LW) | (1 << SPEAKER_RW);

/// Position WAVE (WAVEFORMATEXTENSIBLE) de chaque haut-parleur DTS : C, L, R, Ls, Rs, LFE1,
/// Cs, Lsr, Rsr, Lss, Rss, Lc, Rc, Lh, Ch, Rh, LFE2, Lw, Rw, Oh, Lhs, Rhs, Chr, Lhr, Rhr, Cl,
/// Ll, Rl. En 7.0/7.1 « large », Ls/Rs passent à l'arrière et Lw/Rw au centre avant.
const WAVE_NORMAL: [u8; SPEAKER_COUNT] = [
    2, 0, 1, 9, 10, 3, 8, 4, 5, 9, 10, 6, 7, 12, 13, 14, 3, 6, 7, 11, 12, 14, 16, 15, 17, 8, 4, 5,
];
const WAVE_WIDE: [u8; SPEAKER_COUNT] = [
    2, 0, 1, 4, 5, 3, 8, 4, 5, 9, 10, 6, 7, 12, 13, 14, 3, 6, 7, 11, 12, 14, 16, 15, 17, 8, 4, 5,
];

/// Disposition de sortie : haut-parleurs DTS rendus, dans l'ordre WAVE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SpeakerLayout {
    pub mask: u32,
    pub speakers: [u8; 18],
    pub count: usize,
}

impl SpeakerLayout {
    pub(super) fn from_mask(mask: u32) -> Self {
        let mask = mask & ((1 << SPEAKER_COUNT) - 1);
        let wave = if mask == MASK_7POINT0_WIDE || mask == MASK_7POINT0_WIDE | (1 << SPEAKER_LFE1) {
            &WAVE_WIDE
        } else {
            &WAVE_NORMAL
        };
        let mut owner = [None; 18];
        for speaker in 0..SPEAKER_COUNT {
            if mask & (1 << speaker) != 0 {
                let slot = &mut owner[usize::from(wave[speaker])];
                if slot.is_none() {
                    *slot = Some(speaker as u8);
                }
            }
        }
        let mut speakers = [0; 18];
        let mut count = 0;
        for speaker in owner.into_iter().flatten() {
            speakers[count] = speaker;
            count += 1;
        }
        Self {
            mask,
            speakers,
            count,
        }
    }

    pub(super) fn speakers(&self) -> &[u8] {
        &self.speakers[..self.count]
    }

    /// Plan de sortie du haut-parleur, s'il est rendu.
    #[cfg(test)]
    pub(super) fn plane(&self, speaker: usize) -> Option<usize> {
        self.speakers()
            .iter()
            .position(|&other| usize::from(other) == speaker)
    }
}

#[cfg(test)]
#[path = "dts_speakers_tests.rs"]
mod tests;
