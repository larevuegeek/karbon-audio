//! Tables Parametric Stereo (ISO/IEC 14496-3, 8.6.4 et annexe 8.B), PS de base à 20 bandes.
//!
//! Fichier généré (`gen_tables.py`). Provenance : 3GPP TS 26.410 (26410-i00, `sbr_rom.c`) :
//! arbres de Huffman IID (grossier, fin) et ICC, prototypes g8 et g2 du filtre hybride à
//! 20 bandes ; `K_TO_I_20` découle de `groupBorders` et `bins2groupMap` (vérifié identique).
//! Les tables des outils hors PS de base (IPD/OPD, 34 bandes) viennent du crate
//! `karbon-audio-lgpl` (feature `aac-ps34`).
//! Codage des arbres : comme `aac_sbr_tables`.

/// iid_df0 (3GPP `aBookPsIidFreqDecode`).
pub(crate) const HUFF_IID_DF0: [[i8; 2]; 28] = [
    [-64, 1], [2, 3], [-63, -65], [4, 5], [-62, -66], [6, 7],
    [-61, -67], [8, 9], [-68, -60], [-59, 10], [-69, 11], [-58, 12],
    [-70, 13], [-71, 14], [-57, 15], [16, 17], [-56, -72], [18, 19],
    [-55, -54], [20, 21], [-73, -53], [22, 24], [-74, 23], [-75, -78],
    [25, 26], [-77, -76], [-52, 27], [-51, -50],
];

/// iid_dt0 (3GPP `aBookPsIidTimeDecode`).
pub(crate) const HUFF_IID_DT0: [[i8; 2]; 28] = [
    [-64, 1], [-65, 2], [-63, 3], [-66, 4], [-62, 5], [-67, 6],
    [-61, 7], [-68, 8], [-60, 9], [-69, 10], [-59, 11], [-70, 12],
    [-58, 13], [-57, 14], [-71, 15], [16, 17], [-56, -72], [18, 21],
    [19, 20], [-55, -78], [-77, -76], [22, 25], [23, 24], [-75, -74],
    [-73, -54], [26, 27], [-53, -52], [-51, -50],
];

/// iid_df1 (3GPP `aBookPsIidFineFreqDecode`).
pub(crate) const HUFF_IID_DF1: [[i8; 2]; 60] = [
    [1, -64], [2, 4], [3, -65], [-66, -62], [-63, 5], [6, 7],
    [-67, -61], [8, 9], [-68, -60], [10, 11], [-69, -59], [12, 13],
    [-70, -58], [14, 18], [-57, 15], [16, -72], [-54, 17], [-75, -53],
    [19, 37], [-56, 20], [21, -73], [22, 29], [23, -76], [24, -78],
    [25, 28], [26, 27], [-85, -43], [-83, -45], [-81, -47], [-52, 30],
    [-50, 31], [32, -79], [33, 34], [-82, -46], [35, 36], [-90, -89],
    [-92, -91], [38, -71], [-55, 39], [40, -74], [41, 50], [42, -77],
    [-49, 43], [44, 47], [45, 46], [-86, -42], [-88, -87], [48, 49],
    [-39, -38], [-41, -40], [-51, 51], [52, 59], [53, 56], [54, 55],
    [-35, -34], [-37, -36], [57, 58], [-94, -93], [-84, -44], [-80, -48],
];

/// iid_dt1 (3GPP `aBookPsIidFineTimeDecode`).
pub(crate) const HUFF_IID_DT1: [[i8; 2]; 60] = [
    [1, -64], [-63, 2], [3, -65], [4, 59], [5, 7], [6, -67],
    [-68, -60], [-61, 8], [9, 11], [-59, 10], [-70, -58], [12, 41],
    [13, 20], [14, -71], [-55, 15], [-53, 16], [17, -77], [18, 19],
    [-85, -84], [-46, -45], [-57, 21], [22, 40], [23, 29], [-51, 24],
    [25, 26], [-83, -82], [27, 28], [-90, -38], [-92, -91], [30, 37],
    [31, 34], [32, 33], [-35, -34], [-37, -36], [35, 36], [-94, -93],
    [-89, -39], [38, -79], [39, -81], [-88, -40], [-74, -54], [42, -69],
    [43, 44], [-72, -56], [45, 52], [46, 50], [47, -76], [-49, 48],
    [-47, 49], [-87, -41], [-52, 51], [-78, -50], [53, -73], [54, -75],
    [55, 57], [56, -80], [-86, -42], [-48, 58], [-44, -43], [-66, -62],
];

/// icc_df (3GPP `aBookPsIccFreqDecode`).
pub(crate) const HUFF_ICC_DF: [[i8; 2]; 14] = [
    [-64, 1], [-63, 2], [-65, 3], [-62, 4], [-66, 5], [-61, 6],
    [-67, 7], [-60, 8], [-59, 9], [-68, 10], [-58, 11], [-69, 12],
    [-57, 13], [-70, -71],
];

/// icc_dt (3GPP `aBookPsIccTimeDecode`).
pub(crate) const HUFF_ICC_DT: [[i8; 2]; 14] = [
    [-64, 1], [-63, 2], [-65, 3], [-62, 4], [-66, 5], [-61, 6],
    [-67, 7], [-60, 8], [-68, 9], [-59, 10], [-69, 11], [-58, 12],
    [-70, 13], [-71, -57],
];

/// Prototype g8 (20 bandes) : 7 premières valeurs du filtre symétrique à 13 points
/// (3GPP `p8_13`, en valeur absolue comme dans la norme).
pub(crate) const PROTO_20_Q8: [f32; 7] = [0.00746082949812, 0.02270420949825, 0.04546865930473, 0.07266113929591, 0.09885108575264, 0.11793710567217, 0.125,];
/// Prototype réel g2 des sous-bandes QMF 1 et 2 (20 bandes, 3GPP `p2_6`).
pub(crate) const PROTO_20_Q2: [f32; 7] = [0.0, 0.01899487526049, 0.0, -0.07293139167538, 0.0, 0.30596630545168, 0.5];

/// Bande de paramètres de chaque sous-bande hybride, 20 bandes (tableau 8.48) :
/// `bins2groupMap` pour les dix sous-bandes hybrides, puis chaque groupe QMF de
/// `groupBorders` déplié (3GPP TS 26.410, `sbr_rom.c`).
pub(crate) const K_TO_I_20: [u8; 71] = [1, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 14, 15, 15, 15, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19];

#[cfg(feature = "aac-ps34")]
pub(crate) use karbon_audio_lgpl::aac_ps::{
    F_CENTER_34, HUFF_IPD_DF, HUFF_IPD_DT, HUFF_OPD_DF, HUFF_OPD_DT, K_TO_I_34, PROTO_34_Q4,
    PROTO_34_Q8, PROTO_34_Q12,
};

// Sans la feature `aac-ps34`, le mode 34 bandes n'est jamais choisi (`PsData::is34bands` reste
// faux) : tables neutres, jamais lues.
#[cfg(not(feature = "aac-ps34"))]
pub(crate) const PROTO_34_Q12: [f32; 7] = [0.0; 7];
#[cfg(not(feature = "aac-ps34"))]
pub(crate) const PROTO_34_Q8: [f32; 7] = [0.0; 7];
#[cfg(not(feature = "aac-ps34"))]
pub(crate) const PROTO_34_Q4: [f32; 7] = [0.0; 7];
#[cfg(not(feature = "aac-ps34"))]
pub(crate) const K_TO_I_34: [u8; 91] = [0; 91];
#[cfg(not(feature = "aac-ps34"))]
pub(crate) const F_CENTER_34: [i8; 32] = [0; 32];
