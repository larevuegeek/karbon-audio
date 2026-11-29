//! Tables normatives AC-3 (ATSC A/52 = ETSI TS 102 366 V1.4.1, texte public).
//! Provenance : tailles de trame (tableau 4.13), allocation de bits (tableaux 6.6 à 6.16),
//! quantificateurs (6.17 à 6.23), sous-bandes de couplage (6.24), rematriçage (6.25 à 6.28).
//! La fenêtre de l'IMDCT (tableau 6.33, 5 décimales) est recalculée : fenêtre de
//! Kaiser-Bessel dérivée, alpha = 5, vérifiée contre le tableau dans les tests.

use std::f64::consts::PI;

/// Débits nominaux (kbit/s) indexés par `frmsizecod >> 1` (tableau 4.13).
pub(super) const BIT_RATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

/// Fréquences par `fscod` (48, 44,1 et 32 kHz) ; E-AC-3 : fréquences réduites par `fscod2`.
pub(super) const SAMPLE_RATES: [u32; 3] = [48_000, 44_100, 32_000];
pub(super) const REDUCED_SAMPLE_RATES: [u32; 3] = [24_000, 22_050, 16_000];

/// Taille d'une trame AC-3 en mots de 16 bits (tableau 4.13).
pub(super) fn frame_words(fscod: u8, frmsizecod: u8) -> Option<usize> {
    let rate = *BIT_RATES.get(usize::from(frmsizecod >> 1))? as usize;
    match fscod {
        0 => Some(rate * 2),
        1 => Some(rate * 320 / 147 + usize::from(frmsizecod & 1)),
        2 => Some(rate * 3),
        _ => None,
    }
}

/// Tableaux 6.6 à 6.11 : décroissances, gains et plancher du modèle de masquage.
pub(super) const SLOW_DECAY: [i32; 4] = [0x0f, 0x11, 0x13, 0x15];
pub(super) const FAST_DECAY: [i32; 4] = [0x3f, 0x53, 0x67, 0x7b];
pub(super) const SLOW_GAIN: [i32; 4] = [0x540, 0x4d8, 0x478, 0x410];
pub(super) const DB_PER_BIT: [i32; 4] = [0x000, 0x700, 0x900, 0xb00];
pub(super) const FLOOR: [i32; 8] = [0x2f0, 0x2b0, 0x270, 0x230, 0x1f0, 0x170, 0x0f0, -0x800];
pub(super) const FAST_GAIN: [i32; 8] = [0x080, 0x100, 0x180, 0x200, 0x280, 0x300, 0x380, 0x400];

/// Tableau 6.12 : premier coefficient de chaque bande ; la dernière s'arrête à 253.
pub(super) const BAND_START: [u16; 51] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 31, 34, 37, 40, 43, 46, 49, 55, 61, 67, 73, 79, 85, 97, 109, 121, 133, 157, 181,
    205, 229, 253,
];

/// Tableau 6.13 : bande de chaque coefficient, déduit du tableau 6.12 (0 au-delà de 252).
pub(super) const MASK_TAB: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut band = 0;
    while band < 50 {
        let mut bin = BAND_START[band];
        while bin < BAND_START[band + 1] {
            table[bin as usize] = band as u8;
            bin += 1;
        }
        band += 1;
    }
    table
};

/// Tableau 6.14 : addition logarithmique (les 4 dernières valeurs nulles sont omises).
pub(super) const LOG_ADD: [u16; 256] = [
    0x0040, 0x003f, 0x003e, 0x003d, 0x003c, 0x003b, 0x003a, 0x0039, 0x0038, 0x0037, 0x0036, 0x0035,
    0x0034, 0x0034, 0x0033, 0x0032, 0x0031, 0x0030, 0x002f, 0x002f, 0x002e, 0x002d, 0x002c, 0x002c,
    0x002b, 0x002a, 0x0029, 0x0029, 0x0028, 0x0027, 0x0026, 0x0026, 0x0025, 0x0024, 0x0024, 0x0023,
    0x0023, 0x0022, 0x0021, 0x0021, 0x0020, 0x0020, 0x001f, 0x001e, 0x001e, 0x001d, 0x001d, 0x001c,
    0x001c, 0x001b, 0x001b, 0x001a, 0x001a, 0x0019, 0x0019, 0x0018, 0x0018, 0x0017, 0x0017, 0x0016,
    0x0016, 0x0015, 0x0015, 0x0015, 0x0014, 0x0014, 0x0013, 0x0013, 0x0013, 0x0012, 0x0012, 0x0012,
    0x0011, 0x0011, 0x0011, 0x0010, 0x0010, 0x0010, 0x000f, 0x000f, 0x000f, 0x000e, 0x000e, 0x000e,
    0x000d, 0x000d, 0x000d, 0x000d, 0x000c, 0x000c, 0x000c, 0x000c, 0x000b, 0x000b, 0x000b, 0x000b,
    0x000a, 0x000a, 0x000a, 0x000a, 0x000a, 0x0009, 0x0009, 0x0009, 0x0009, 0x0009, 0x0008, 0x0008,
    0x0008, 0x0008, 0x0008, 0x0008, 0x0007, 0x0007, 0x0007, 0x0007, 0x0007, 0x0007, 0x0006, 0x0006,
    0x0006, 0x0006, 0x0006, 0x0006, 0x0006, 0x0006, 0x0005, 0x0005, 0x0005, 0x0005, 0x0005, 0x0005,
    0x0005, 0x0005, 0x0004, 0x0004, 0x0004, 0x0004, 0x0004, 0x0004, 0x0004, 0x0004, 0x0004, 0x0004,
    0x0004, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003, 0x0003,
    0x0003, 0x0003, 0x0003, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002,
    0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0002, 0x0001, 0x0001,
    0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001,
    0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001,
    0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0001, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000,
];

/// Tableau 6.15 : seuil d'audition par `fscod` et par bande.
pub(super) const HEARING_THRESHOLD: [[u16; 50]; 3] = [
    [
        0x04d0, 0x04d0, 0x0440, 0x0400, 0x03e0, 0x03c0, 0x03b0, 0x03b0, 0x03a0, 0x03a0, 0x03a0,
        0x03a0, 0x03a0, 0x0390, 0x0390, 0x0390, 0x0380, 0x0380, 0x0370, 0x0370, 0x0360, 0x0360,
        0x0350, 0x0350, 0x0340, 0x0340, 0x0330, 0x0320, 0x0310, 0x0300, 0x02f0, 0x02f0, 0x02f0,
        0x02f0, 0x0300, 0x0310, 0x0340, 0x0390, 0x03e0, 0x0420, 0x0460, 0x0490, 0x04a0, 0x0460,
        0x0440, 0x0440, 0x0520, 0x0800, 0x0840, 0x0840,
    ],
    [
        0x04f0, 0x04f0, 0x0460, 0x0410, 0x03e0, 0x03d0, 0x03c0, 0x03b0, 0x03b0, 0x03a0, 0x03a0,
        0x03a0, 0x03a0, 0x03a0, 0x0390, 0x0390, 0x0390, 0x0380, 0x0380, 0x0380, 0x0370, 0x0370,
        0x0360, 0x0360, 0x0350, 0x0350, 0x0340, 0x0340, 0x0320, 0x0310, 0x0300, 0x02f0, 0x02f0,
        0x02f0, 0x02f0, 0x0300, 0x0320, 0x0350, 0x0390, 0x03e0, 0x0420, 0x0450, 0x04a0, 0x0490,
        0x0460, 0x0440, 0x0480, 0x0630, 0x0840, 0x0840,
    ],
    [
        0x0580, 0x0580, 0x04b0, 0x0450, 0x0420, 0x03f0, 0x03e0, 0x03d0, 0x03c0, 0x03b0, 0x03b0,
        0x03b0, 0x03a0, 0x03a0, 0x03a0, 0x03a0, 0x03a0, 0x03a0, 0x03a0, 0x03a0, 0x0390, 0x0390,
        0x0390, 0x0390, 0x0380, 0x0380, 0x0380, 0x0370, 0x0360, 0x0350, 0x0340, 0x0330, 0x0320,
        0x0310, 0x0300, 0x02f0, 0x02f0, 0x02f0, 0x0300, 0x0310, 0x0330, 0x0350, 0x03c0, 0x0410,
        0x0470, 0x04a0, 0x0460, 0x0440, 0x0450, 0x04e0,
    ],
];

/// Tableau 6.16 : pointeurs d'allocation de bits.
pub(super) const BAP_TAB: [u8; 64] = [
    0, 1, 1, 1, 1, 1, 2, 2, 3, 3, 3, 4, 4, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8, 8, 9, 9, 9, 9,
    10, 10, 10, 10, 11, 11, 11, 11, 12, 12, 12, 12, 13, 13, 13, 13, 14, 14, 14, 14, 14, 14, 14, 14,
    15, 15, 15, 15, 15, 15, 15, 15, 15,
];

/// Tableau 6.17 : bits des mantisses asymétriques (bap 6 à 15).
pub(super) const QUANT_BITS: [u8; 16] = [0, 0, 0, 3, 0, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

/// Tableaux 6.19 à 6.23 : valeur d'un code symétrique à `levels` niveaux, (2·code − (n − 1)) / n.
/// Les codes hors plage (groupes invalides) suivent la même formule.
pub(super) const fn symmetric(code: u32, levels: u32) -> f32 {
    (2.0 * code as f32 - (levels as f32 - 1.0)) / levels as f32
}

/// Groupes de mantisses (§ 6.3.5) : 3 codes à 3 niveaux sur 5 bits, 3 codes à 5 niveaux sur
/// 7 bits, 2 codes à 11 niveaux sur 7 bits.
pub(super) const GROUP_3: [[f32; 3]; 32] = {
    let mut table = [[0.0; 3]; 32];
    let mut code = 0;
    while code < 32 {
        table[code] = [
            symmetric(code as u32 / 9, 3),
            symmetric(code as u32 % 9 / 3, 3),
            symmetric(code as u32 % 3, 3),
        ];
        code += 1;
    }
    table
};
pub(super) const GROUP_5: [[f32; 3]; 128] = {
    let mut table = [[0.0; 3]; 128];
    let mut code = 0;
    while code < 128 {
        table[code] = [
            symmetric(code as u32 / 25, 5),
            symmetric(code as u32 % 25 / 5, 5),
            symmetric(code as u32 % 5, 5),
        ];
        code += 1;
    }
    table
};
pub(super) const GROUP_11: [[f32; 2]; 128] = {
    let mut table = [[0.0; 2]; 128];
    let mut code = 0;
    while code < 128 {
        table[code] = [symmetric(code as u32 / 11, 11), symmetric(code as u32 % 11, 11)];
        code += 1;
    }
    table
};
pub(super) const LEVELS_7: [f32; 8] = {
    let mut table = [0.0; 8];
    let mut code = 0;
    while code < 8 {
        table[code] = symmetric(code as u32, 7);
        code += 1;
    }
    table
};
pub(super) const LEVELS_15: [f32; 16] = {
    let mut table = [0.0; 16];
    let mut code = 0;
    while code < 16 {
        table[code] = symmetric(code as u32, 15);
        code += 1;
    }
    table
};

/// 2^-e pour les exposants 0 à 24 (et au-delà pour les coordonnées).
pub(super) const POW2_NEG: [f32; 64] = {
    let mut table = [0.0f32; 64];
    let mut value = 1.0f64;
    let mut index = 0;
    while index < 64 {
        table[index] = value as f32;
        value *= 0.5;
        index += 1;
    }
    table
};

/// Bornes des bandes de rematriçage (tableaux 6.25 à 6.28) ; la dernière est coupée par la
/// fin des canaux (début du couplage ou de l'extension spectrale).
pub(super) const REMATRIX_BANDS: [usize; 5] = [13, 25, 37, 61, 253];

/// Fenêtre de Kaiser-Bessel dérivée (alpha = 5) de 256 points : moitié montante de la
/// fenêtre de 512 points du tableau 6.33.
pub(super) fn kbd_window() -> [f32; 256] {
    const LENGTH: usize = 256;
    let alpha = 5.0 * PI / LENGTH as f64;
    let bessel = |x: f64| {
        // I0 par sa série entière : convergence rapide pour les arguments utilisés.
        let (mut sum, mut term, mut k) = (1.0f64, 1.0f64, 1.0f64);
        while term > 1e-20 * sum {
            term *= (x / (2.0 * k)) * (x / (2.0 * k));
            sum += term;
            k += 1.0;
        }
        sum
    };
    let mut kaiser = [0.0f64; LENGTH + 1];
    for (index, value) in kaiser.iter_mut().enumerate() {
        let ratio = (4.0 * index as f64 / (2 * LENGTH) as f64) - 1.0;
        *value = bessel(alpha * LENGTH as f64 * (1.0 - ratio * ratio).max(0.0).sqrt() / 1.0);
    }
    let total: f64 = kaiser.iter().sum();
    let mut window = [0.0f32; LENGTH];
    let mut sum = 0.0;
    for (index, value) in window.iter_mut().enumerate() {
        sum += kaiser[index];
        *value = (sum / total).sqrt() as f32;
    }
    window
}

#[cfg(test)]
#[path = "ac3_tables_tests.rs"]
mod tests;
