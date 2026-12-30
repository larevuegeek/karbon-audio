//! Enceintes d'une présentation, dans l'ordre des plans rendus.

/// Les dix-huit premières suivent l'ordre du masque de canaux WAVE ; l'ordre de cette
/// énumération est celui des plans d'un bloc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Speaker {
    FrontLeft,
    FrontRight,
    FrontCenter,
    LowFrequency,
    BackLeft,
    BackRight,
    FrontLeftOfCenter,
    FrontRightOfCenter,
    BackCenter,
    SideLeft,
    SideRight,
    TopCenter,
    TopFrontLeft,
    TopFrontCenter,
    TopFrontRight,
    /// Après les trois enceintes hautes arrière du masque WAVE, absentes du format.
    WideLeft = 18,
    WideRight,
    SurroundDirectLeft,
    SurroundDirectRight,
    LowFrequency2,
    TopSideLeft,
    TopSideRight,
}

use Speaker::*;

pub const MAX_CHANNELS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    speakers: [Speaker; MAX_CHANNELS],
    count: usize,
}

impl Layout {
    pub const MONO: Self = Self {
        speakers: [FrontCenter; MAX_CHANNELS],
        count: 1,
    };
    pub const STEREO: Self = Self {
        speakers: [
            FrontLeft, FrontRight, FrontLeft, FrontLeft, FrontLeft, FrontLeft, FrontLeft, FrontLeft,
        ],
        count: 2,
    };

    pub fn speakers(&self) -> &[Speaker] {
        &self.speakers[..self.count]
    }

    pub fn channels(&self) -> usize {
        self.count
    }

    /// Masque de canaux WAVE, si toutes les enceintes y ont une place.
    #[cfg(test)]
    pub fn wave_mask(&self) -> Option<u32> {
        self.speakers().iter().try_fold(0, |mask, &speaker| {
            (speaker <= TopFrontRight).then_some(mask | 1 << speaker as u32)
        })
    }

    /// Rassemble des groupes d'enceintes ; `None` au-delà de huit canaux.
    fn from_groups<'a>(groups: impl Iterator<Item = &'a [Speaker]>) -> Option<Self> {
        let mut layout = Self {
            speakers: [FrontLeft; MAX_CHANNELS],
            count: 0,
        };
        for &speaker in groups.flatten() {
            *layout.speakers.get_mut(layout.count)? = speaker;
            layout.count += 1;
        }
        Some(layout)
    }

    /// Même disposition dans l'ordre des plans rendus, et la place de chacun de ses canaux.
    pub(crate) fn sorted(mut self) -> (Self, [usize; MAX_CHANNELS]) {
        let original = self;
        self.speakers[..self.count].sort_unstable();
        let mut planes = [0; MAX_CHANNELS];
        for (plane, speaker) in planes.iter_mut().zip(original.speakers()) {
            *plane = self
                .speakers()
                .iter()
                .position(|other| other == speaker)
                .unwrap_or(0);
        }
        (self, planes)
    }
}

const FRONT: &[Speaker] = &[FrontLeft, FrontRight];
const CENTER: &[Speaker] = &[FrontCenter];
const LFE: &[Speaker] = &[LowFrequency];
const SIDES: &[Speaker] = &[SideLeft, SideRight];
const BACK: &[Speaker] = &[BackCenter];

/// Présentations à 6 et 8 canaux de TrueHD : un groupe par bit (tables 7 et 10 de Dolby).
const TRUEHD_GROUPS: [&[Speaker]; 13] = [
    FRONT,
    CENTER,
    LFE,
    SIDES,
    &[TopFrontLeft, TopFrontRight],
    &[FrontLeftOfCenter, FrontRightOfCenter],
    &[BackLeft, BackRight],
    BACK,
    &[TopCenter],
    &[SurroundDirectLeft, SurroundDirectRight],
    &[WideLeft, WideRight],
    &[TopFrontCenter],
    &[LowFrequency2],
];

/// `top_sides` : lecture selon la table 11 (bit 11 des drapeaux), où le bit 4 désigne les
/// enceintes hautes latérales.
pub(crate) fn truehd(assignment: u32, top_sides: bool) -> Option<Layout> {
    const TOP_SIDES: &[Speaker] = &[TopSideLeft, TopSideRight];
    Layout::from_groups((0..13).filter(|bit| assignment >> bit & 1 != 0).map(|bit| {
        if top_sides && bit == 4 {
            TOP_SIDES
        } else {
            TRUEHD_GROUPS[bit]
        }
    }))
}

/// Les 21 dispositions du DVD-Audio, canaux du premier groupe d'abord : le flux les range dans
/// cet ordre.
pub(crate) fn mlp(arrangement: u32) -> Option<Layout> {
    let groups: &[&[Speaker]] = match arrangement {
        0 => &[CENTER],
        1 => &[FRONT],
        2 => &[FRONT, BACK],
        3 => &[FRONT, SIDES],
        4 => &[FRONT, LFE],
        5 => &[FRONT, LFE, BACK],
        6 => &[FRONT, LFE, SIDES],
        7 => &[FRONT, CENTER],
        8 | 13 => &[FRONT, CENTER, BACK],
        9 | 14 => &[FRONT, CENTER, SIDES],
        10 | 15 => &[FRONT, CENTER, LFE],
        11 | 16 => &[FRONT, CENTER, LFE, BACK],
        12 | 17 => &[FRONT, CENTER, LFE, SIDES],
        18 => &[FRONT, SIDES, LFE],
        19 => &[FRONT, SIDES, CENTER],
        20 => &[FRONT, SIDES, CENTER, LFE],
        _ => return None,
    };
    Layout::from_groups(groups.iter().copied())
}

#[cfg(test)]
#[path = "truehd_layout_tests.rs"]
mod tests;
