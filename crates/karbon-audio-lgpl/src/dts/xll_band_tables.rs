//! Recombinaison des deux bandes de fréquence de l'XLL (DTS-HD Master Audio à 192 kHz).

// Valeurs de référence recopiées telles quelles.
#![allow(clippy::approx_constant, clippy::excessive_precision)]

/// Banc de recombinaison des deux bandes de fréquence XLL (192 kHz) : 4 coefficients Q22 de
/// treillis puis 2 × 8 coefficients Q23. Absent de la norme : extrait de
/// `libavcodec/dcadata.c` (FFmpeg, licence LGPL 2.1 ou ultérieure).
#[rustfmt::skip]
pub const BAND_COEFFICIENTS: [i32; 20] = [
    868669, -5931642, -1228483, 4194304,
    -20577, 122631, -393647, 904476,
    -1696305, 2825313, -4430736, 6791313,
    41153, -245210, 785564, -1788164,
    3259333, -5074941, 6928550, -8204883,
];
