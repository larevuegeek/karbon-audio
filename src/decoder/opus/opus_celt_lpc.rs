//! Outils du masquage CELT (libopus, celt_lpc.c et pitch.c, version flottante) :
//! autocorrélation, Levinson-Durbin, filtres RIF/RII et recherche de hauteur tonale.

pub(crate) const LPC_ORDER: usize = 24;
pub(crate) const PLC_PITCH_LAG_MAX: usize = 720;
pub(crate) const PLC_PITCH_LAG_MIN: usize = 100;

/// Produit scalaire séquentiel (même ordre de sommation que la référence).
#[inline(always)]
fn inner_prod(x: &[f32], y: &[f32]) -> f32 {
    let mut sum = 0f32;
    for (&a, &b) in x.iter().zip(y) {
        sum += a * b;
    }
    sum
}

/// Autocorrélation de `x` (fenêtrée sur `window.len()` échantillons à chaque bord).
pub(crate) fn autocorr(x: &[f32], ac: &mut [f32], window: &[f32], lag: usize, scratch: &mut [f32]) {
    let n = x.len();
    let overlap = window.len();
    let xx = &mut scratch[..n];
    xx.copy_from_slice(x);
    for i in 0..overlap {
        let w = window[i];
        xx[i] = x[i] * w;
        xx[n - i - 1] = x[n - i - 1] * w;
    }
    let fast = n - lag;
    for k in 0..=lag {
        let mut sum = inner_prod(&xx[..fast], &xx[k..k + fast]);
        let mut d = 0f32;
        for i in k + fast..n {
            d += xx[i] * xx[i - k];
        }
        sum += d;
        ac[k] = sum;
    }
}

/// Levinson-Durbin : `lpc` (ordre `lpc.len()`) depuis `ac`.
pub(crate) fn lpc_from_autocorr(lpc: &mut [f32], ac: &[f32]) {
    let p = lpc.len();
    lpc.fill(0.0);
    let mut error = ac[0];
    if ac[0] <= 1e-10 {
        return;
    }
    for i in 0..p {
        let mut rr = 0f32;
        for j in 0..i {
            rr += lpc[j] * ac[i - j];
        }
        rr += ac[i + 1];
        let r = -(rr / error);
        lpc[i] = r;
        for j in 0..(i + 1) >> 1 {
            let tmp1 = lpc[j];
            let tmp2 = lpc[i - 1 - j];
            lpc[j] = tmp1 + r * tmp2;
            lpc[i - 1 - j] = tmp2 + r * tmp1;
        }
        error -= r * r * error;
        if error <= 0.001 * ac[0] {
            break;
        }
    }
}

/// RIF : `y[i] = x[i] + Σ num[j]·x[i-j-1]`, l'historique étant les `ord` échantillons
/// précédant `x` dans `signal` (`x` = `signal[ord..]`).
pub(crate) fn fir(signal: &[f32], num: &[f32], y: &mut [f32]) {
    let ord = num.len();
    let n = y.len();
    let mut rnum = [0f32; LPC_ORDER];
    for i in 0..ord {
        rnum[i] = num[ord - i - 1];
    }
    for i in 0..n {
        let mut sum = signal[ord + i];
        for j in 0..ord {
            sum += rnum[j] * signal[i + j];
        }
        y[i] = sum;
    }
}

/// RII : `y[i] = x[i] - Σ den[j]·y[i-j-1]`, en place ; `mem` = dernières sorties (la plus
/// récente d'abord), mis à jour.
pub(crate) fn iir(xy: &mut [f32], den: &[f32], mem: &mut [f32], scratch: &mut [f32]) {
    let ord = den.len();
    let n = xy.len();
    let mut rden = [0f32; LPC_ORDER];
    for i in 0..ord {
        rden[i] = den[ord - i - 1];
    }
    let y = &mut scratch[..n + ord];
    for i in 0..ord {
        y[i] = -mem[ord - i - 1];
    }
    y[ord..].fill(0.0);
    let mut i = 0;
    while i + 3 < n {
        let mut sum = [xy[i], xy[i + 1], xy[i + 2], xy[i + 3]];
        for j in 0..ord {
            let r = rden[j];
            sum[0] += r * y[i + j];
            sum[1] += r * y[i + j + 1];
            sum[2] += r * y[i + j + 2];
            sum[3] += r * y[i + j + 3];
        }
        y[i + ord] = -sum[0];
        xy[i] = sum[0];
        sum[1] += y[i + ord] * den[0];
        y[i + ord + 1] = -sum[1];
        xy[i + 1] = sum[1];
        sum[2] += y[i + ord + 1] * den[0];
        sum[2] += y[i + ord] * den[1];
        y[i + ord + 2] = -sum[2];
        xy[i + 2] = sum[2];
        sum[3] += y[i + ord + 2] * den[0];
        sum[3] += y[i + ord + 1] * den[1];
        sum[3] += y[i + ord] * den[2];
        y[i + ord + 3] = -sum[3];
        xy[i + 3] = sum[3];
        i += 4;
    }
    while i < n {
        let mut sum = xy[i];
        for j in 0..ord {
            sum -= rden[j] * y[i + j];
        }
        y[i + ord] = sum;
        xy[i] = sum;
        i += 1;
    }
    for k in 0..ord {
        mem[k] = xy[n - k - 1];
    }
}

/// Signal sous-échantillonné par 2 et blanchi pour la recherche de hauteur tonale.
pub(crate) fn pitch_downsample(channels: &[&[f32]], x_lp: &mut [f32], scratch: &mut [f32]) {
    let len = x_lp.len();
    for (c, x) in channels.iter().enumerate() {
        for i in 1..len {
            let value = 0.25 * x[2 * i - 1] + 0.25 * x[2 * i + 1] + 0.5 * x[2 * i];
            if c == 0 { x_lp[i] = value } else { x_lp[i] += value }
        }
        let value = 0.25 * x[1] + 0.5 * x[0];
        if c == 0 { x_lp[0] = value } else { x_lp[0] += value }
    }
    let mut ac = [0f32; 5];
    autocorr(x_lp, &mut ac, &[], 4, scratch);
    ac[0] *= 1.0001;
    for i in 1..=4 {
        ac[i] -= ac[i] * (0.008 * i as f32) * (0.008 * i as f32);
    }
    let mut lpc = [0f32; 4];
    lpc_from_autocorr(&mut lpc, &ac);
    let mut tmp = 1f32;
    for value in &mut lpc {
        tmp *= 0.9;
        *value *= tmp;
    }
    let c1 = 0.8f32;
    let lpc2 = [lpc[0] + 0.8, lpc[1] + c1 * lpc[0], lpc[2] + c1 * lpc[1], lpc[3] + c1 * lpc[2], c1 * lpc[3]];
    let mut mem = [0f32; 5];
    for value in x_lp.iter_mut() {
        let mut sum = *value;
        for k in 0..5 {
            sum += lpc2[k] * mem[k];
        }
        mem = [*value, mem[0], mem[1], mem[2], mem[3]];
        *value = sum;
    }
}

fn find_best_pitch(xcorr: &[f32], y: &[f32], len: usize, best: &mut [usize; 2]) {
    let mut syy = 1f32;
    let mut best_num = [-1f32; 2];
    let mut best_den = [0f32; 2];
    *best = [0, 1];
    for &value in &y[..len] {
        syy += value * value;
    }
    for (i, &corr) in xcorr.iter().enumerate() {
        if corr > 0.0 {
            let corr16 = corr * 1e-12;
            let num = corr16 * corr16;
            if num * best_den[1] > best_num[1] * syy {
                if num * best_den[0] > best_num[0] * syy {
                    best_num[1] = best_num[0];
                    best_den[1] = best_den[0];
                    best[1] = best[0];
                    best_num[0] = num;
                    best_den[0] = syy;
                    best[0] = i;
                } else {
                    best_num[1] = num;
                    best_den[1] = syy;
                    best[1] = i;
                }
            }
        }
        syy += y[i + len] * y[i + len] - y[i] * y[i];
        syy = syy.max(1.0);
    }
}

/// Recherche de la période (en échantillons du signal sous-échantillonné ×2).
pub(crate) fn pitch_search(
    x_lp: &[f32],
    y: &[f32],
    len: usize,
    max_pitch: usize,
    scratch: &mut [f32],
) -> usize {
    let lag = len + max_pitch;
    let (x_lp4, rest) = scratch.split_at_mut(len >> 2);
    let (y_lp4, rest) = rest.split_at_mut(lag >> 2);
    let xcorr = &mut rest[..max_pitch >> 1];
    for j in 0..len >> 2 {
        x_lp4[j] = x_lp[2 * j];
    }
    for j in 0..lag >> 2 {
        y_lp4[j] = y[2 * j];
    }
    for i in 0..max_pitch >> 2 {
        xcorr[i] = inner_prod(x_lp4, &y_lp4[i..i + (len >> 2)]);
    }
    let mut best = [0usize; 2];
    find_best_pitch(&xcorr[..max_pitch >> 2], y_lp4, len >> 2, &mut best);
    for i in 0..max_pitch >> 1 {
        xcorr[i] = 0.0;
        if (i as isize - 2 * best[0] as isize).abs() > 2 && (i as isize - 2 * best[1] as isize).abs() > 2 {
            continue;
        }
        let sum = inner_prod(&x_lp[..len >> 1], &y[i..i + (len >> 1)]);
        xcorr[i] = sum.max(-1.0);
    }
    find_best_pitch(&xcorr[..max_pitch >> 1], y, len >> 1, &mut best);
    let offset: isize = if best[0] > 0 && best[0] < (max_pitch >> 1) - 1 {
        let a = xcorr[best[0] - 1];
        let b = xcorr[best[0]];
        let c = xcorr[best[0] + 1];
        if c - a > 0.7 * (b - a) {
            1
        } else if a - c > 0.7 * (b - c) {
            -1
        } else {
            0
        }
    } else {
        0
    };
    (2 * best[0] as isize - offset).max(0) as usize
}
