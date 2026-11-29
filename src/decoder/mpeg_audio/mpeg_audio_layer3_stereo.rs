//! Stéréo jointe de la couche III : M/S (milieu/côté) et stéréo d'intensité, MPEG-1 et MPEG-2.
//!
//! En stéréo d'intensité, les bandes hautes où le canal droit est entièrement nul ne portent
//! qu'un signal (canal gauche) et une position (facteur d'échelle du canal droit). La frontière
//! se cherche depuis le haut du spectre ; en blocs courts, chaque fenêtre a la sienne. Les
//! bandes sous la frontière sont en M/S si ce mode est actif.

use super::mpeg_audio_header::FrameHeader;
use super::mpeg_audio_layer3::GranuleChannel;
use super::mpeg_audio_layer3_tables::{
    LONG_BANDS, Layer3Tables, MIXED_BANDS, MIXED_SWITCH, SHORT_WINDOW_BANDS,
};
use std::f32::consts::FRAC_1_SQRT_2;

fn mid_side(mid: &mut [f32], side: &mut [f32]) {
    for (m, s) in mid.iter_mut().zip(side) {
        let left = (*m + *s) * FRAC_1_SQRT_2;
        let right = (*m - *s) * FRAC_1_SQRT_2;
        *m = left;
        *s = right;
    }
}

#[inline]
fn is_zero(band: &[f32]) -> bool {
    band.iter().all(|&value| value == 0.0)
}

/// Positions d'intensité : table des coefficients et première position invalide.
struct Intensity<'a> {
    ratios: &'a [(f32, f32)],
    invalid: u8,
    mid_side: bool,
}

impl Intensity<'_> {
    fn apply(&self, position: u8, left: &mut [f32], right: &mut [f32]) {
        if position < self.invalid {
            let (ratio_left, ratio_right) = self.ratios[usize::from(position)];
            for (l, r) in left.iter_mut().zip(right) {
                let value = *l;
                *l = ratio_left * value;
                *r = ratio_right * value;
            }
        } else if self.mid_side {
            mid_side(left, right);
        }
    }
}

pub(super) fn process_stereo(
    header: &FrameHeader,
    left_info: &mut GranuleChannel,
    right_info: &mut GranuleChannel,
    left: &mut [f32; 576],
    right: &mut [f32; 576],
    tables: &Layer3Tables,
) {
    let use_mid_side = header.mode_extension & 2 != 0;
    let use_intensity = header.mode_extension & 1 != 0;
    let end = left_info.rzero.max(right_info.rzero);
    let bound = if use_intensity {
        let intensity = if header.is_mpeg1() {
            Intensity {
                ratios: &tables.intensity_mpeg1,
                invalid: 7,
                mid_side: use_mid_side,
            }
        } else {
            Intensity {
                ratios: &tables.intensity_lsf[(right_info.scalefac_compress & 1) as usize],
                invalid: 31,
                mid_side: use_mid_side,
            }
        };
        if right_info.is_short() {
            intensity_short(header, right_info, &intensity, end, left, right)
        } else {
            intensity_long(header, right_info, &intensity, end, left, right)
        }
    } else {
        end
    };
    if use_mid_side && bound > 0 {
        mid_side(&mut left[..bound], &mut right[..bound]);
    }
    left_info.rzero = end;
    right_info.rzero = end;
}

fn intensity_long(
    header: &FrameHeader,
    right_info: &GranuleChannel,
    intensity: &Intensity<'_>,
    end: usize,
    left: &mut [f32; 576],
    right: &mut [f32; 576],
) -> usize {
    let bands = &LONG_BANDS[header.sample_rate_index];
    let mut positions = [0u8; 22];
    positions.copy_from_slice(&right_info.scalefacs[..22]);
    // La bande 21 n'a pas de position propre : celle de la bande 20.
    positions[21] = positions[20];
    let mut bound = end;
    for band in (0..22).rev() {
        let (start, stop) = (bands[band], bands[band + 1]);
        if start < right_info.rzero && !is_zero(&right[start..stop]) {
            break;
        }
        intensity.apply(
            positions[band],
            &mut left[start..stop],
            &mut right[start..stop],
        );
        bound = start;
    }
    bound
}

fn intensity_short(
    header: &FrameHeader,
    right_info: &GranuleChannel,
    intensity: &Intensity<'_>,
    end: usize,
    left: &mut [f32; 576],
    right: &mut [f32; 576],
) -> usize {
    let rate = header.sample_rate_index;
    let (short_bands, long_bands, mut index): (&[usize], Option<&[usize]>, usize) =
        if right_info.mixed {
            let bands = &MIXED_BANDS[rate];
            let switch = MIXED_SWITCH[rate];
            (&bands[switch..], Some(&bands[..=switch]), bands.len() - 1)
        } else {
            (&SHORT_WINDOW_BANDS[rate][..], None, 39)
        };
    // La dernière bande n'a pas de positions propres : celles de la bande précédente.
    let mut positions = [0u8; 39];
    positions[..36].copy_from_slice(&right_info.scalefacs[..36]);
    positions.copy_within(33..36, 36);

    let mut window_zero = [true; 3];
    let mut bound = end;
    let mut found = false;
    let band_count = (short_bands.len() - 1) / 3;
    for band in (0..band_count).rev() {
        let edges = &short_bands[3 * band..3 * band + 4];
        for window in (0..3).rev() {
            let (start, stop) = (edges[window], edges[window + 1]);
            window_zero[window] = window_zero[window] && is_zero(&right[start..stop]);
            if window_zero[window] {
                intensity.apply(
                    positions[index - 1],
                    &mut left[start..stop],
                    &mut right[start..stop],
                );
            } else if intensity.mid_side {
                mid_side(&mut left[start..stop], &mut right[start..stop]);
            }
            index -= 1;
        }
        bound = edges[0];
        found = window_zero.iter().all(|&zero| !zero);
        if found {
            break;
        }
    }
    if !found && let Some(long_bands) = long_bands {
        for pair in long_bands.windows(2).rev() {
            let (start, stop) = (pair[0], pair[1]);
            if !is_zero(&right[start..stop]) {
                break;
            }
            intensity.apply(
                positions[index - 1],
                &mut left[start..stop],
                &mut right[start..stop],
            );
            index -= 1;
            bound = start;
        }
    }
    bound
}
