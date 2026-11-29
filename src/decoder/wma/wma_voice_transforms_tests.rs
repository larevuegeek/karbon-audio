use super::*;

/// TFD réelle « demi » de la référence (longueur ≡ 2 mod 4), déroulée pas à pas : TFD
/// complexe de la suite entrelacée puis recombinaison, valeurs intermédiaires comprises.
fn literal_half(input: &[f64], scale: f64, real: bool) -> Vec<f64> {
    let length = input.len();
    let (len2, len4) = (length / 2, length / 4);
    let mut out = vec![0.0; length + 2];
    for k in 0..len2 {
        let (mut re, mut im) = (0.0, 0.0);
        for n in 0..len2 {
            let angle = -2.0 * PI * (k * n) as f64 / len2 as f64;
            let (xr, xi) = (input[2 * n], input[2 * n + 1]);
            re += xr * angle.cos() - xi * angle.sin();
            im += xr * angle.sin() + xi * angle.cos();
        }
        out[2 * k] = re;
        out[2 * k + 1] = im;
    }
    let m = scale;
    let fact = [m, m, m, -m, 0.5 * m, if real { 1.0 / scale } else { -0.5 * m }, 0.5 * m, -0.5 * m];
    let step = 2.0 * PI / length as f64;
    let tcos = |i: usize| (i as f64 * step).cos();
    let tsin = |i: usize| -(((length - i * 4) as f64 / 4.0) * step).cos();
    let mut dc = out[0];
    out[0] = dc + out[1];
    dc -= out[1];
    out[0] *= fact[0];
    dc *= fact[1];
    out[2 * len4] *= fact[2];
    let pair = |out: &[f64], i: usize, j: usize| {
        let (sf_re, sf_im, sl_re, sl_im) = (out[2 * i], out[2 * i + 1], out[2 * j], out[2 * j + 1]);
        let t0 = if real { fact[4] * (sf_re + sl_re) } else { fact[5] * (sf_im - sl_im) };
        (t0, fact[6] * (sf_im + sl_im), fact[7] * (sf_re - sl_re))
    };
    let (t0, t1, t2) = pair(&out, len4, len4 + 1);
    let middle = if real { t0 - (t1 * tcos(len4) - t2 * tsin(len4)) } else { t0 + (t1 * tsin(len4) + t2 * tcos(len4)) };
    for i in 1..=len4 {
        let (t0, t1, t2) = pair(&out, i, len2 - i);
        if real {
            let t3 = t1 * tcos(i) - t2 * tsin(i);
            out[i] = t0 + t3;
            out[length - i] = t0 - t3;
        } else {
            let t3 = t1 * tsin(i) + t2 * tcos(i);
            out[i - 1] = t3 - t0;
            out[length - i - 1] = t0 + t3;
        }
    }
    for i in 1..if real { len4 } else { len4 + 1 } {
        out[len2 - i] = out[length - i];
    }
    if real {
        out[len2] = dc;
        out[len4 + 1] = middle * fact[5];
    } else {
        out[len4] = middle;
    }
    out
}

fn signal(length: usize, seed: u32) -> Vec<f32> {
    let mut state = seed;
    (0..length)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1 << 23) as f32 - 1.0
        })
        .collect()
}

#[test]
fn dct_and_dst_follow_the_reference_algorithm() {
    let transforms = Transforms::new();
    for seed in 1..6 {
        let source = signal(130, seed);
        let mut sequence = vec![0f64; 126];
        for i in 0..63 {
            sequence[i] = f64::from(source[i]);
            if i > 0 {
                sequence[126 - i] = f64::from(source[i]);
            }
        }
        sequence[63] = f64::from(source[63]);
        let expected = literal_half(&sequence, 1.0 / 64.0, true);
        let mut actual = [0f32; 130];
        transforms.dct_i(&source, &mut actual);
        for k in 0..64 {
            assert!((f64::from(actual[k]) - expected[k]).abs() < 1e-5, "DCT {k}");
        }

        let mut sequence = vec![0f64; 130];
        for i in 1..65 {
            sequence[i] = -f64::from(source[i - 1]);
            sequence[130 - i] = f64::from(source[i - 1]);
        }
        let expected = literal_half(&sequence, 1.0 / 64.0, false);
        transforms.dst_i(&source, &mut actual);
        for k in 0..65 {
            assert!((f64::from(actual[k]) - expected[k]).abs() < 1e-5, "DST {k}");
        }
    }
}

#[test]
fn real_transforms_are_inverse() {
    let transforms = Transforms::new();
    // Entrée nulle au-delà de 64 échantillons, comme les LPC inclinées du post-filtre.
    let mut source = signal(128, 7);
    source[64..].fill(0.0);
    let mut spectrum = [0f32; 130];
    transforms.rdft(&source, &mut spectrum);
    let mut back = [0f32; 128];
    transforms.irdft(&spectrum, &mut back, 128);
    for (a, b) in back.iter().zip(&source) {
        assert!((a - 128.0 * b).abs() < 1e-3);
    }
}

#[test]
fn forward_real_transform_matches_the_definition() {
    let transforms = Transforms::new();
    // Les LPC inclinées n'occupent que les 18 premiers échantillons (16 LSP + 2).
    let mut source = signal(130, 11);
    source[18..].fill(0.0);
    let mut spectrum = [0f32; 130];
    transforms.rdft(&source, &mut spectrum);
    for k in 0..=64 {
        let (mut re, mut im) = (0f64, 0f64);
        for (n, &value) in source[..128].iter().enumerate() {
            let angle = -2.0 * PI * (k * n) as f64 / 128.0;
            re += f64::from(value) * angle.cos();
            im += f64::from(value) * angle.sin();
        }
        if k == 0 || k == 64 {
            im = 0.0;
        }
        // Simple précision : écart de l'ordre de quelques ulp de la somme des modules.
        assert!((f64::from(spectrum[2 * k]) - re).abs() < 1e-5, "re {k}");
        assert!((f64::from(spectrum[2 * k + 1]) - im).abs() < 1e-5, "im {k}");
    }
}
