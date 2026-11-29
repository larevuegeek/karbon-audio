//! Tables de la couche III : bandes de facteurs d'échelle (ISO/IEC 11172-3 tableau B.8,
//! ISO/IEC 13818-3 tableau B.2 et extension 2.5), puis constantes calculées une seule fois
//! (puissance 4/3, gains, stéréo d'intensité, anti-repliement, fenêtres et cosinus de l'IMDCT).

use std::f64::consts::{FRAC_1_SQRT_2, PI, SQRT_2};
use std::sync::LazyLock;

/// Début de chaque bande longue (22 bandes), par indice de fréquence.
pub(super) const LONG_BANDS: [[usize; 23]; 9] = [
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 52, 62, 74, 90, 110, 134, 162, 196, 238, 288, 342,
        418, 576,
    ],
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 42, 50, 60, 72, 88, 106, 128, 156, 190, 230, 276, 330,
        384, 576,
    ],
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 54, 66, 82, 102, 126, 156, 194, 240, 296, 364, 448,
        550, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    // 24 kHz : la bande commençant à 332 (et non 330) est la valeur retenue par les décodeurs usuels.
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 114, 136, 162, 194, 232, 278, 332, 394, 464,
        540, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 12, 24, 36, 48, 60, 72, 88, 108, 132, 160, 192, 232, 280, 336, 400, 476, 566, 568, 570,
        572, 574, 576,
    ],
];

/// Début de chaque bande courte (13 bandes) dans une fenêtre de 192 raies.
const SHORT_BANDS: [[usize; 14]; 9] = [
    [0, 4, 8, 12, 16, 22, 30, 40, 52, 66, 84, 106, 136, 192],
    [0, 4, 8, 12, 16, 22, 28, 38, 50, 64, 80, 100, 126, 192],
    [0, 4, 8, 12, 16, 22, 30, 42, 58, 78, 104, 138, 180, 192],
    [0, 4, 8, 12, 18, 24, 32, 42, 56, 74, 100, 132, 174, 192],
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 136, 180, 192],
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 134, 174, 192],
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 134, 174, 192],
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 134, 174, 192],
    [0, 8, 16, 24, 36, 52, 72, 96, 124, 160, 162, 164, 166, 192],
];

/// Bandes courtes entrelacées : début de chaque (bande, fenêtre) dans les 576 raies du granule,
/// les trois fenêtres d'une bande se suivant (39 bandes-fenêtres puis 576).
pub(super) static SHORT_WINDOW_BANDS: LazyLock<[[usize; 40]; 9]> = LazyLock::new(|| {
    let mut tables = [[0; 40]; 9];
    for (table, bands) in tables.iter_mut().zip(&SHORT_BANDS) {
        for band in 0..13 {
            let width = bands[band + 1] - bands[band];
            for window in 0..3 {
                table[3 * band + window] = 3 * bands[band] + window * width;
            }
        }
        table[39] = 576;
    }
    tables
});

/// Bandes des blocs mixtes : `MIXED_SWITCH[i]` bandes longues, puis des bandes-fenêtres courtes.
pub(super) const MIXED_SWITCH: [usize; 9] = [8, 8, 8, 6, 6, 6, 6, 6, 3];

pub(super) static MIXED_BANDS: LazyLock<[Vec<usize>; 9]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        let short = &SHORT_WINDOW_BANDS[index];
        let mut bands: Vec<usize> = LONG_BANDS[index][..MIXED_SWITCH[index]].to_vec();
        if index == 8 {
            // 8 kHz : aucune convention commune ; même découpage que le décodeur de référence.
            bands.extend_from_slice(&[36, 40, 44, 48, 56, 64]);
        }
        bands.extend_from_slice(&short[9..]);
        bands
    })
});

/// Préaccentuation (tableau B.6).
pub(super) const PRETAB: [u8; 22] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0,
];

/// Longueurs (slen1, slen2) des facteurs d'échelle MPEG-1, indexées par scalefac_compress.
pub(super) const SLEN: [(u32, u32); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (3, 0),
    (1, 1),
    (1, 2),
    (1, 3),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 1),
    (3, 2),
    (3, 3),
    (4, 2),
    (4, 3),
];

/// Nombre de facteurs d'échelle par groupe (MPEG-2, ISO/IEC 13818-3 § 2.4.3.2) :
/// [cas de scalefac_compress][long, court, mixte][groupe]. Les trois premiers cas concernent
/// le canal droit en stéréo d'intensité.
pub(super) const LSF_BAND_COUNTS: [[[usize; 4]; 3]; 6] = [
    [[7, 7, 7, 0], [12, 12, 12, 0], [6, 15, 12, 0]],
    [[6, 6, 6, 3], [12, 9, 9, 6], [6, 12, 9, 6]],
    [[8, 8, 5, 0], [15, 12, 9, 0], [6, 18, 9, 0]],
    [[6, 5, 5, 5], [9, 9, 9, 9], [6, 9, 9, 9]],
    [[6, 5, 7, 3], [9, 9, 12, 6], [6, 9, 12, 6]],
    [[11, 10, 0, 0], [18, 18, 0, 0], [15, 18, 0, 0]],
];

/// Plus grand |valeur| codable : 15 + 2^13 − 1.
pub(super) const POW43_LEN: usize = 8207;
/// Décalage de la table des gains : exposant minimal en quarts d'octave.
pub(super) const GAIN_OFFSET: i32 = 340;

pub(super) struct Layer3Tables {
    /// |x|^(4/3).
    pub(super) pow43: Vec<f32>,
    /// 2^(e / 4) pour e = indice − GAIN_OFFSET.
    pub(super) gain: Vec<f32>,
    /// Stéréo d'intensité MPEG-1 : (k_gauche, k_droite) pour is_pos 0 à 6.
    pub(super) intensity_mpeg1: [(f32, f32); 7],
    /// Stéréo d'intensité MPEG-2 : [bit faible de scalefac_compress][is_pos].
    pub(super) intensity_lsf: [[(f32, f32); 32]; 2],
    /// Anti-repliement (tableau B.9) : cs et ca.
    pub(super) antialias_cs: [f32; 8],
    pub(super) antialias_ca: [f32; 8],
    /// Fenêtres de l'IMDCT longue : normale, début, fin (36 points).
    pub(super) window_long: [[f32; 36]; 3],
    /// Fenêtre d'un bloc court (12 points).
    pub(super) window_short: [f32; 12],
    /// DCT-IV rapide de 18 points : 2 cos(π(2k + 1)/72), 2 cos(π(2k + 1)/36) et
    /// cos(π(2k + 1)m/18) de la DCT-II de 9 points (k < 4).
    pub(super) scale72: [f32; 18],
    pub(super) scale36: [f32; 9],
    pub(super) cos9: [[f32; 4]; 9],
    /// DCT-IV de 6 points : cos(π/6 (n + ½)(k + ½)), rangée par k.
    pub(super) cos6: [[f32; 6]; 6],
}

pub(super) static TABLES: LazyLock<Layer3Tables> = LazyLock::new(|| {
    let pow43 = (0..POW43_LEN)
        .map(|value| (value as f32).powf(4.0 / 3.0))
        .collect();
    let gain = (0..400)
        .map(|index| 2f64.powf(0.25 * f64::from(index - GAIN_OFFSET)) as f32)
        .collect();

    let mut intensity_mpeg1 = [(0f32, 0f32); 7];
    for (position, ratio) in intensity_mpeg1.iter_mut().enumerate() {
        let tangent = (PI / 12.0 * position as f64).tan();
        *ratio = (
            (tangent / (1.0 + tangent)) as f32,
            (1.0 / (1.0 + tangent)) as f32,
        );
    }
    intensity_mpeg1[6] = (1.0, 0.0);

    let scales = [1.0 / SQRT_2.sqrt(), FRAC_1_SQRT_2];
    let mut intensity_lsf = [[(0f32, 0f32); 32]; 2];
    for (table, scale) in intensity_lsf.iter_mut().zip(scales) {
        for (position, ratio) in table.iter_mut().enumerate() {
            *ratio = if position % 2 == 1 {
                (scale.powf((position + 1) as f64 / 2.0) as f32, 1.0)
            } else {
                (1.0, scale.powf(position as f64 / 2.0) as f32)
            };
        }
    }

    const C: [f64; 8] = [
        -0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037,
    ];
    let mut antialias_cs = [0f32; 8];
    let mut antialias_ca = [0f32; 8];
    for i in 0..8 {
        let root = (1.0 + C[i] * C[i]).sqrt();
        antialias_cs[i] = (1.0 / root) as f32;
        antialias_ca[i] = (C[i] / root) as f32;
    }

    let long = |i: usize| (PI / 36.0 * (i as f64 + 0.5)).sin() as f32;
    let short = |i: usize| (PI / 12.0 * (i as f64 + 0.5)).sin() as f32;
    let mut window_long = [[0f32; 36]; 3];
    for i in 0..36 {
        window_long[0][i] = long(i);
    }
    for i in 0..18 {
        window_long[1][i] = long(i);
    }
    for i in 18..24 {
        window_long[1][i] = 1.0;
    }
    for i in 24..30 {
        window_long[1][i] = short(i - 18);
    }
    for i in 6..12 {
        window_long[2][i] = short(i - 6);
    }
    for i in 12..18 {
        window_long[2][i] = 1.0;
    }
    for i in 18..36 {
        window_long[2][i] = long(i);
    }
    let mut window_short = [0f32; 12];
    for (i, value) in window_short.iter_mut().enumerate() {
        *value = short(i);
    }

    let scale72 = std::array::from_fn(|k| (2.0 * (PI * (2 * k + 1) as f64 / 72.0).cos()) as f32);
    let scale36 = std::array::from_fn(|k| (2.0 * (PI * (2 * k + 1) as f64 / 36.0).cos()) as f32);
    let cos9 = std::array::from_fn(|m| {
        std::array::from_fn(|k| (PI * ((2 * k + 1) * m) as f64 / 18.0).cos() as f32)
    });
    let mut cos6 = [[0f32; 6]; 6];
    for (k, row) in cos6.iter_mut().enumerate() {
        for (n, value) in row.iter_mut().enumerate() {
            *value = (PI / 6.0 * (n as f64 + 0.5) * (k as f64 + 0.5)).cos() as f32;
        }
    }

    Layer3Tables {
        pow43,
        gain,
        intensity_mpeg1,
        intensity_lsf,
        antialias_cs,
        antialias_ca,
        window_long,
        window_short,
        scale72,
        scale36,
        cos9,
        cos6,
    }
});
