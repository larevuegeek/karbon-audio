//! Réduction multicanal → stéréo (recommandation ITU-R BS.775).
//!
//! Pour une sortie qui n'accepte que deux canaux (SACD multicanal, FLAC 5.1 sur
//! un DAC stéréo). Canaux dans l'ordre WAVE : avant gauche, avant droit, centre,
//! LFE, arrière gauche, arrière droit (le LFE est écarté, comme le recommande
//! BS.775) ; en 6.1, arrière centre puis côtés ; en 7.1, arrières puis côtés,
//! les uns et les autres traités en canaux d'ambiance. Les coefficients sont
//! normalisés pour qu'un signal plein sur tous les canaux n'écrête pas.

/// Atténuation du centre et des arrières : −3 dB.
const SIDE: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Rôle de chaque canal, d'après leur nombre (disposition WAVE / SACD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Left,
    Right,
    Center,
    Lfe,
    LeftSurround,
    RightSurround,
    /// Arrière centre (6.1) : moitié à gauche, moitié à droite.
    BackCenter,
}

fn layout(channels: usize) -> &'static [Role] {
    use Role::*;
    match channels {
        3 => &[Left, Right, Center],
        4 => &[Left, Right, LeftSurround, RightSurround],
        5 => &[Left, Right, Center, LeftSurround, RightSurround],
        7 => &[Left, Right, Center, Lfe, BackCenter, LeftSurround, RightSurround],
        8 => &[Left, Right, Center, Lfe, LeftSurround, RightSurround, LeftSurround, RightSurround],
        _ => &[Left, Right, Center, Lfe, LeftSurround, RightSurround],
    }
}

/// Coefficients (gauche, droite) de chaque canal source, normalisés.
pub fn stereo_coefficients(channels: usize) -> Vec<(f32, f32)> {
    let roles = layout(channels);
    let raw: Vec<(f32, f32)> = (0..channels)
        .map(|index| match roles.get(index) {
            Some(Role::Left) => (1.0, 0.0),
            Some(Role::Right) => (0.0, 1.0),
            Some(Role::Center) => (SIDE, SIDE),
            Some(Role::LeftSurround) => (SIDE, 0.0),
            Some(Role::RightSurround) => (0.0, SIDE),
            Some(Role::BackCenter) => (0.5, 0.5),
            Some(Role::Lfe) | None => (0.0, 0.0),
        })
        .collect();
    let left: f32 = raw.iter().map(|(l, _)| l).sum();
    let right: f32 = raw.iter().map(|(_, r)| r).sum();
    let norm = left.max(right).max(1.0);
    raw.into_iter().map(|(l, r)| (l / norm, r / norm)).collect()
}

/// Mélange `planes` (un plan par canal, `frames` trames) dans `out` (gauche, droite).
pub fn downmix_stereo(planes: &[Vec<f32>], frames: usize, coefficients: &[(f32, f32)], out: &mut [Vec<f32>; 2]) {
    let [left, right] = out;
    left.clear();
    right.clear();
    left.resize(frames, 0.0);
    right.resize(frames, 0.0);
    for (plane, &(to_left, to_right)) in planes.iter().zip(coefficients) {
        if to_left != 0.0 {
            left.iter_mut().zip(&plane[..frames]).for_each(|(sum, sample)| *sum += sample * to_left);
        }
        if to_right != 0.0 {
            right.iter_mut().zip(&plane[..frames]).for_each(|(sum, sample)| *sum += sample * to_right);
        }
    }
}
