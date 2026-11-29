//! Sous-modes de Speex (débit, dictionnaires, gain du filtre en peigne) et déquantification
//! de la prédiction à long terme (hauteur) et de l'innovation.

use super::speex_bits::SpeexBits;
use super::speex_dsp::speex_rand;
use super::speex_lsp::LspQuantizer;
use super::speex_tables::{
    EXC_5_64_TABLE, EXC_5_256_TABLE, EXC_8_128_TABLE, EXC_10_16_TABLE, EXC_10_32_TABLE, EXC_20_32_TABLE, GAIN_CDBK_LBR, GAIN_CDBK_NB,
    HEXC_10_32_TABLE, HEXC_TABLE,
};

/// Prédiction à long terme.
#[derive(Debug, Clone, Copy)]
pub(super) enum Pitch {
    /// Gain unique imposé à toute la trame, hauteur en boucle ouverte.
    Forced,
    /// Trois coefficients pris dans un dictionnaire de `1 << gain_bits` entrées.
    ThreeTap { gains: &'static [i8], gain_bits: u32, pitch_bits: u32 },
}

/// Innovation.
#[derive(Debug, Clone, Copy)]
pub(super) enum Innovation {
    /// Bruit seul.
    Noise,
    /// Quantification vectorielle par sous-vecteurs.
    Split { subvector: usize, count: usize, shapes: &'static [i8], shape_bits: u32, signed: bool },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Submode {
    /// −1 : hauteur codée par sous-trame ; sinon écart permis autour de la hauteur globale.
    pub lbr_pitch: i32,
    pub forced_pitch_gain: bool,
    /// Bits du gain par sous-trame (0, 1 ou 3).
    pub subframe_gain: u32,
    pub double_codebook: bool,
    pub lsp: LspQuantizer,
    /// `None` : bande haute sans prédiction (modes larges).
    pub pitch: Option<Pitch>,
    /// `None` : bande haute repliée depuis la bande basse.
    pub innovation: Option<Innovation>,
    pub comb_gain: f32,
}

const fn split(subvector: usize, count: usize, shapes: &'static [i8], shape_bits: u32, signed: bool) -> Option<Innovation> {
    Some(Innovation::Split { subvector, count, shapes, shape_bits, signed })
}

const fn three_tap(gains: &'static [i8], gain_bits: u32, pitch_bits: u32) -> Option<Pitch> {
    Some(Pitch::ThreeTap { gains, gain_bits, pitch_bits })
}

#[allow(clippy::too_many_arguments)]
const fn narrowband(lbr_pitch: i32, forced: bool, subframe_gain: u32, double: bool, lsp: LspQuantizer, pitch: Option<Pitch>, innovation: Option<Innovation>, comb_gain: f32) -> Option<Submode> {
    Some(Submode { lbr_pitch, forced_pitch_gain: forced, subframe_gain, double_codebook: double, lsp, pitch, innovation, comb_gain })
}

/// Sous-modes de la bande étroite, indexés par le numéro transmis (0 : trame vide).
pub(super) static NARROWBAND_SUBMODES: [Option<Submode>; 9] = {
    use LspQuantizer::{LowBitrate, Narrowband};
    [
        None,
        // 2 150 bit/s, « vocodeur » pour le bruit de confort.
        narrowband(0, true, 0, false, LowBitrate, Some(Pitch::Forced), Some(Innovation::Noise), -1.0),
        // 5 950 bit/s.
        narrowband(0, false, 0, false, LowBitrate, three_tap(&GAIN_CDBK_LBR, 5, 0), split(10, 4, &EXC_10_16_TABLE, 4, false), 0.6),
        // 8 000 bit/s.
        narrowband(-1, false, 1, false, LowBitrate, three_tap(&GAIN_CDBK_LBR, 5, 7), split(10, 4, &EXC_10_32_TABLE, 5, false), 0.55),
        // 11 000 bit/s.
        narrowband(-1, false, 1, false, LowBitrate, three_tap(&GAIN_CDBK_LBR, 5, 7), split(8, 5, &EXC_8_128_TABLE, 7, false), 0.45),
        // 15 000 bit/s.
        narrowband(-1, false, 3, false, Narrowband, three_tap(&GAIN_CDBK_NB, 7, 7), split(5, 8, &EXC_5_64_TABLE, 6, false), 0.25),
        // 18 200 bit/s.
        narrowband(-1, false, 3, false, Narrowband, three_tap(&GAIN_CDBK_NB, 7, 7), split(5, 8, &EXC_5_256_TABLE, 8, false), 0.15),
        // 24 600 bit/s.
        narrowband(-1, false, 3, true, Narrowband, three_tap(&GAIN_CDBK_NB, 7, 7), split(5, 8, &EXC_5_64_TABLE, 6, false), 0.05),
        // 3 950 bit/s.
        narrowband(0, true, 0, false, LowBitrate, Some(Pitch::Forced), split(20, 2, &EXC_20_32_TABLE, 5, false), 0.5),
    ]
};

const fn high(double: bool, innovation: Option<Innovation>) -> Option<Submode> {
    Some(Submode {
        lbr_pitch: 0,
        forced_pitch_gain: false,
        subframe_gain: 1,
        double_codebook: double,
        lsp: LspQuantizer::High,
        pitch: None,
        innovation,
        comb_gain: -1.0,
    })
}

/// Sous-modes de la bande haute (large bande ; l'ultra-large n'emploie que le premier).
pub(super) static HIGH_SUBMODES: [Option<Submode>; 5] = [
    None,
    high(false, None),
    high(false, split(10, 4, &HEXC_10_32_TABLE, 5, false)),
    high(false, split(8, 5, &HEXC_TABLE, 7, true)),
    high(true, split(8, 5, &HEXC_TABLE, 7, true)),
];

/// Somme des gains de hauteur ramenée à un seul coefficient (en double précision, comme
/// l'expression de libspeex).
pub(super) fn gain_3tap_to_1tap(gain: &[f32; 3]) -> f32 {
    let side = |value: f32| if value > 0.0 { f64::from(value) } else { -0.5 * f64::from(value) };
    (f64::from(gain[1].abs()) + side(gain[0]) + side(gain[2])) as f32
}

/// Contribution du dictionnaire adaptatif d'une sous-trame : `exc[base..]` est l'excitation
/// courante, précédée de l'historique ; renvoie la hauteur et les trois gains.
pub(super) fn pitch_unquant(
    pitch: Pitch,
    exc: &mut [f32],
    base: usize,
    exc_out: &mut [f32],
    start: usize,
    pitch_coef: f32,
    bits: &mut SpeexBits,
) -> (usize, [f32; 3]) {
    match pitch {
        Pitch::Forced => {
            let coef = if f64::from(pitch_coef) > 0.99 { 0.99f64 as f32 } else { pitch_coef };
            for i in 0..exc_out.len() {
                exc_out[i] = exc[base + i - start] * coef;
                exc[base + i] = exc_out[i];
            }
            (start, [0.0, coef, 0.0])
        }
        Pitch::ThreeTap { gains, gain_bits, pitch_bits } => {
            let pitch = bits.unpack(pitch_bits) as usize + start;
            let index = bits.unpack(gain_bits) as usize;
            let gain: [f32; 3] = std::array::from_fn(|tap| (0.015625 * f64::from(gains[index * 4 + tap]) + 0.5) as f32);
            exc_out.fill(0.0);
            let nsf = exc_out.len();
            for i in 0..3 {
                let pp = pitch + 1 - i;
                let tap = gain[2 - i];
                let first = nsf.min(pp);
                for j in 0..first {
                    exc_out[j] += tap * exc[base + j - pp];
                }
                let second = nsf.min(pp + pitch);
                for j in first..second {
                    exc_out[j] += tap * exc[base + j - pp - pitch];
                }
            }
            (pitch, gain)
        }
    }
}

/// Innovation d'une sous-trame, ajoutée à `exc` (supposé nul).
pub(super) fn innovation_unquant(innovation: Innovation, exc: &mut [f32], bits: &mut SpeexBits, seed: &mut u32) {
    match innovation {
        Innovation::Noise => {
            for value in exc {
                *value = speex_rand(1.0, seed);
            }
        }
        Innovation::Split { subvector, count, shapes, shape_bits, signed } => {
            let mut entries = [(false, 0usize); 8];
            for entry in &mut entries[..count] {
                let negative = signed && bits.unpack(1) != 0;
                *entry = (negative, bits.unpack(shape_bits) as usize);
            }
            for (part, &(negative, index)) in entries[..count].iter().enumerate() {
                let sign = if negative { -1.0 } else { 1.0 };
                let shape = &shapes[index * subvector..][..subvector];
                for (value, &code) in exc[part * subvector..][..subvector].iter_mut().zip(shape) {
                    *value = (f64::from(*value) + sign * 0.03125 * f64::from(code)) as f32;
                }
            }
        }
    }
}
