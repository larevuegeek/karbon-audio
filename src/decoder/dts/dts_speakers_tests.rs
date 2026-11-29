use super::*;

const SPEAKER_LSR: usize = 7;
const SPEAKER_RSR: usize = 8;

fn mask(speakers: &[usize]) -> u32 {
    speakers
        .iter()
        .fold(0, |mask, &speaker| mask | (1 << speaker))
}

fn order(speakers: &[usize]) -> Vec<usize> {
    SpeakerLayout::from_mask(mask(speakers))
        .speakers()
        .iter()
        .map(|&speaker| usize::from(speaker))
        .collect()
}

#[test]
fn orders_51_and_61_like_wave() {
    let five_one = [
        SPEAKER_C,
        SPEAKER_L,
        SPEAKER_R,
        SPEAKER_LS,
        SPEAKER_RS,
        SPEAKER_LFE1,
    ];
    assert_eq!(
        order(&five_one),
        [
            SPEAKER_L,
            SPEAKER_R,
            SPEAKER_C,
            SPEAKER_LFE1,
            SPEAKER_LS,
            SPEAKER_RS
        ]
    );
    // Cs (arrière centre) entre le LFE et les surrounds latéraux.
    let mut six_one = five_one.to_vec();
    six_one.push(SPEAKER_CS);
    assert_eq!(
        order(&six_one),
        [
            SPEAKER_L,
            SPEAKER_R,
            SPEAKER_C,
            SPEAKER_LFE1,
            SPEAKER_CS,
            SPEAKER_LS,
            SPEAKER_RS
        ]
    );
}

#[test]
fn orders_71_with_rear_and_side_surrounds() {
    // Core Lss/Rss (côtés) et XXCh Lsr/Rsr (arrière) : FL FR FC LFE BL BR SL SR.
    let speakers = [
        SPEAKER_C,
        SPEAKER_L,
        SPEAKER_R,
        SPEAKER_LSS,
        SPEAKER_RSS,
        SPEAKER_LFE1,
        SPEAKER_LSR,
        SPEAKER_RSR,
    ];
    assert_eq!(
        order(&speakers),
        [
            SPEAKER_L,
            SPEAKER_R,
            SPEAKER_C,
            SPEAKER_LFE1,
            SPEAKER_LSR,
            SPEAKER_RSR,
            SPEAKER_LSS,
            SPEAKER_RSS
        ]
    );
}

#[test]
fn orders_wide_71_with_surrounds_at_the_back() {
    let speakers = [
        SPEAKER_C,
        SPEAKER_L,
        SPEAKER_R,
        SPEAKER_LS,
        SPEAKER_RS,
        SPEAKER_LFE1,
        SPEAKER_LW,
        SPEAKER_RW,
    ];
    // 7.1 « large » : Ls/Rs en BL/BR, Lw/Rw en FLC/FRC.
    assert_eq!(
        order(&speakers),
        [
            SPEAKER_L,
            SPEAKER_R,
            SPEAKER_C,
            SPEAKER_LFE1,
            SPEAKER_LS,
            SPEAKER_RS,
            SPEAKER_LW,
            SPEAKER_RW
        ]
    );
}

#[test]
fn keeps_the_first_of_two_speakers_at_one_wave_position() {
    // Ls et Lss tombent tous deux en SL : seul Ls est rendu.
    let layout = SpeakerLayout::from_mask(mask(&[SPEAKER_L, SPEAKER_R, SPEAKER_LS, SPEAKER_LSS]));
    assert_eq!(layout.count, 3);
    assert_eq!(layout.plane(SPEAKER_LS), Some(2));
    assert_eq!(layout.plane(SPEAKER_LSS), None);
    // Bits au-delà des 28 haut-parleurs ignorés.
    assert_eq!(SpeakerLayout::from_mask(u32::MAX << 28).count, 0);
}
