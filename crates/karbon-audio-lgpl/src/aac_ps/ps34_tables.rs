//! Tables Parametric Stereo hors PS de base (ISO/IEC 14496-3, 8.6.4 et annexe 8.B) : codes
//! IPD/OPD, prototypes g12, g8 et g4 du filtre hybride à 34 bandes, correspondances k -> i
//! (tableau 8.49) et fréquences centrales des sous-bandes hybrides à 34 bandes.
//!
//! Faute de texte public de la norme pour ces outils, les valeurs sont extraites par script
//! des fichiers de données de FFmpeg (`aacpsdata.c`, `aacps_tablegen.h`, LGPL 2.1 ou
//! ultérieure). Codage des arbres : comme `aac_sbr_tables` de karbon-audio.

// Valeurs de référence recopiées telles quelles.
#![allow(clippy::approx_constant, clippy::excessive_precision)]

/// ipd_df (FFmpeg `aacpsdata.c`).
pub const HUFF_IPD_DF: [[i8; 2]; 7] = [
    [1, -64], [2, 4], [-63, 3], [-60, -59], [5, 6], [-61, -58],
    [-62, -57],
];

/// ipd_dt (FFmpeg `aacpsdata.c`).
pub const HUFF_IPD_DT: [[i8; 2]; 7] = [
    [1, -64], [2, 6], [3, 5], [-59, 4], [-60, -61], [-62, -58],
    [-63, -57],
];

/// opd_df (FFmpeg `aacpsdata.c`).
pub const HUFF_OPD_DF: [[i8; 2]; 7] = [
    [1, -64], [2, 3], [-57, -63], [4, 5], [-61, -58], [-62, 6],
    [-59, -60],
];

/// opd_dt (FFmpeg `aacpsdata.c`).
pub const HUFF_OPD_DT: [[i8; 2]; 7] = [
    [1, -64], [2, 6], [3, 4], [-59, -62], [-58, 5], [-60, -61],
    [-63, -57],
];

/// Prototype Q12 (34 bandes, FFmpeg `g0_Q12`).
pub const PROTO_34_Q12: [f32; 7] = [0.04081179924692, 0.03812810994926, 0.05144908135699, 0.06399831151592, 0.07428313801106, 0.08100347892914, 0.08333333333333,];

/// Prototype Q8 (34 bandes, FFmpeg `g1_Q8`).
pub const PROTO_34_Q8: [f32; 7] = [0.01565675600122, 0.03752716391991, 0.05417891378782, 0.08417044116767, 0.10307344158036, 0.12222452249753, 0.125,];

/// Prototype Q4 (34 bandes, FFmpeg `g2_Q4`).
pub const PROTO_34_Q4: [f32; 7] = [-0.05908211155639, -0.04871498374946, 0.0, 0.07778723915851, 0.16486303567403, 0.23279856662996, 0.25,];

/// Bande de paramètres de chaque sous-bande hybride, 34 bandes (tableau 8.49).
pub const K_TO_I_34: [u8; 91] = [0, 1, 2, 3, 4, 5, 6, 6, 7, 2, 1, 0, 10, 10, 4, 5, 6, 7, 8, 9, 10, 11, 12, 9, 14, 11, 12, 13, 14, 15, 16, 13, 16, 17, 18, 19, 20, 21, 22, 22, 23, 23, 24, 24, 25, 25, 26, 26, 27, 27, 27, 28, 28, 28, 29, 29, 29, 30, 30, 30, 31, 31, 31, 31, 32, 32, 32, 32, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33];

/// Fréquences centrales des 32 premières sous-bandes hybrides à 34 bandes, en 1/24 de bande QMF.
pub const F_CENTER_34: [i8; 32] = [2, 6, 10, 14, 18, 22, 26, 30, 34, -10, -6, -2, 51, 57, 15, 21, 27, 33, 39, 45, 54, 66, 78, 42, 102, 66, 78, 90, 102, 114, 126, 90];
