//! Tables de fréquences SBR (ISO/IEC 14496-3, 4.6.18.3.2) : table maîtresse, tables de haute
//! et basse résolution, bandes de bruit, patchs du générateur HF (4.6.18.6.3) et bandes du
//! limiteur. Les arrondis suivent la référence flottante (FFmpeg) : `powf`, `log2f` et arrondi
//! au pair (`lrintf`), pour des tables identiques.

/// Paramètres d'en-tête dont tout changement réinitialise le SBR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpectrumParams {
    pub start_freq: u8,
    pub stop_freq: u8,
    pub xover_band: u8,
    pub freq_scale: u8,
    pub alter_scale: u8,
    pub noise_bands: u8,
}

impl SpectrumParams {
    /// Valeur impossible : le prochain en-tête force une réinitialisation.
    pub(crate) const UNSET: Self = Self {
        start_freq: u8::MAX,
        stop_freq: u8::MAX,
        xover_band: u8::MAX,
        freq_scale: u8::MAX,
        alter_scale: u8::MAX,
        noise_bands: u8::MAX,
    };
}

/// Plus grand nombre de patchs toléré (la norme en permet 5, un flux de test en a 6).
pub(crate) const MAX_PATCHES: usize = 6;

#[derive(Debug, Clone)]
pub(crate) struct FrequencyTables {
    /// Bande de départ k0 de la table maîtresse.
    pub k0: usize,
    /// Première bande QMF du SBR et nombre de bandes SBR.
    pub kx: usize,
    pub m: usize,
    /// Nombre de bandes en basse (0) et haute (1) résolution.
    pub n: [usize; 2],
    pub low: [u8; 65],
    pub high: [u8; 65],
    pub n_q: usize,
    pub noise: [u8; 6],
    pub n_lim: usize,
    pub limiter: [u8; 64],
    pub patches: usize,
    pub patch_bands: [u8; MAX_PATCHES + 1],
    pub patch_start: [u8; MAX_PATCHES + 1],
}

/// Arrondi de `lrintf` : au plus proche, à égalité vers le pair.
fn lrint(value: f32) -> i32 {
    value.round_ties_even() as i32
}

/// Largeurs de `count` bandes géométriques de `start` à `stop` (produit cumulé en f32).
fn make_bands(bands: &mut [i32], start: i32, stop: i32, count: usize) {
    let base = (stop as f32 / start as f32).powf(1.0 / count as f32);
    let mut product = start as f32;
    let mut previous = start;
    for band in &mut bands[..count - 1] {
        product *= base;
        let present = lrint(product);
        *band = present - previous;
        previous = present;
    }
    bands[count - 1] = stop - previous;
}

/// Décalage de bande de départ selon la fréquence SBR (tableau 4.82 de la norme) ; k0 qui en
/// résulte vérifié contre les tables `sbr_start_freq_*` du 3GPP TS 26.410 de 16 à 48 kHz et
/// par les flux de conformité au-delà.
fn start_offsets(rate: u32) -> Option<[i8; 16]> {
    Some(match rate {
        16000 => [-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7],
        22050 => [-5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13],
        24000 => [-5, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
        32000 => [-6, -4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
        44100 | 48000 | 64000 => [-4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20],
        88200 | 96000 | 128000 | 176400 | 192000 => [-2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20, 24],
        _ => return None,
    })
}

/// Table maîtresse (4.6.18.3.2.1) : bornes f_master[0..=n_master], k0, k2.
fn master_table(params: &SpectrumParams, rate: u32, master: &mut [i32; 65]) -> Option<(usize, usize, usize)> {
    let offsets = start_offsets(rate)?;
    let base: u32 = match rate {
        ..32000 => 3000,
        32000..64000 => 4000,
        _ => 5000,
    };
    let start_min = ((base << 7) + (rate >> 1)) / rate;
    let stop_min = ((base << 8) + (rate >> 1)) / rate;
    let k0 = start_min as i32 + i32::from(*offsets.get(usize::from(params.start_freq))?);
    let mut k2 = match params.stop_freq {
        0..14 => {
            let mut steps = [0i32; 13];
            make_bands(&mut steps, stop_min as i32, 64, 13);
            steps.sort_unstable();
            stop_min as i32 + steps[..usize::from(params.stop_freq)].iter().sum::<i32>()
        }
        14 => 2 * k0,
        15 => 3 * k0,
        _ => return None,
    };
    k2 = k2.min(64);
    let max_subbands = match rate {
        ..=32000 => 48,
        44100 => 35,
        _ => 32,
    };
    if k0 <= 0 || k2 - k0 > max_subbands {
        return None;
    }
    let xover = usize::from(params.xover_band);
    let n_master;
    if params.freq_scale == 0 {
        let dk = i32::from(params.alter_scale) + 1;
        let count = (((k2 - k0 + (dk & 2)) >> dk) << 1).max(0) as usize;
        if count == 0 || xover >= count || count > 64 {
            return None;
        }
        master[1..=count].fill(dk);
        let difference = k2 - k0 - count as i32 * dk;
        if difference < 0 {
            master[1] -= 1;
            if difference < -1 {
                master[2] -= 1;
            }
        } else if difference > 0 {
            master[count] += 1;
        }
        master[0] = k0;
        for k in 1..=count {
            master[k] += master[k - 1];
        }
        n_master = count;
    } else {
        let half_bands = 7 - i32::from(params.freq_scale);
        let two_regions = 49 * k2 > 110 * k0;
        let k1 = if two_regions { 2 * k0 } else { k2 };
        let bands0 = lrint(half_bands as f32 * (k1 as f32 / k0 as f32).log2()) * 2;
        if bands0 <= 0 || bands0 > 64 {
            return None;
        }
        let bands0 = bands0 as usize;
        let mut vk0 = [0i32; 65];
        make_bands(&mut vk0[1..], k0, k1, bands0);
        vk0[1..=bands0].sort_unstable();
        let max_step0 = vk0[bands0];
        vk0[0] = k0;
        for k in 1..=bands0 {
            if vk0[k] <= 0 {
                return None;
            }
            vk0[k] += vk0[k - 1];
        }
        if two_regions {
            let warp = if params.alter_scale != 0 { 0.769_230_77_f32 } else { 1.0 };
            let bands1 = lrint(half_bands as f32 * warp * (k2 as f32 / k1 as f32).log2()) * 2;
            if bands1 <= 0 || bands0 + bands1 as usize > 64 {
                return None;
            }
            let bands1 = bands1 as usize;
            let mut vk1 = [0i32; 65];
            make_bands(&mut vk1[1..], k1, k2, bands1);
            let min_step1 = vk1[1..=bands1].iter().copied().min().unwrap_or(0);
            if min_step1 < max_step0 {
                vk1[1..=bands1].sort_unstable();
                let change = (max_step0 - vk1[1]).min((vk1[bands1] - vk1[1]) >> 1);
                vk1[1] += change;
                vk1[bands1] -= change;
            }
            vk1[1..=bands1].sort_unstable();
            vk1[0] = k1;
            for k in 1..=bands1 {
                if vk1[k] <= 0 {
                    return None;
                }
                vk1[k] += vk1[k - 1];
            }
            n_master = bands0 + bands1;
            if xover >= n_master {
                return None;
            }
            master[..=bands0].copy_from_slice(&vk0[..=bands0]);
            master[bands0 + 1..=n_master].copy_from_slice(&vk1[1..=bands1]);
        } else {
            n_master = bands0;
            if xover >= n_master {
                return None;
            }
            master[..=bands0].copy_from_slice(&vk0[..=bands0]);
        }
    }
    Some((n_master, k0 as usize, k2 as usize))
}

impl FrequencyTables {
    /// Tables dérivées d'un en-tête ; `None` si le flux viole les contraintes de la norme.
    /// `rate` : fréquence SBR nominale (double de celle du cœur).
    pub(crate) fn new(params: &SpectrumParams, rate: u32, limiter_bands: u8) -> Option<Self> {
        let mut master = [0i32; 65];
        let (n_master, k0, k2) = master_table(params, rate, &mut master)?;
        if master[..=n_master].iter().any(|&band| !(0..=64).contains(&band)) {
            return None;
        }
        let xover = usize::from(params.xover_band);
        let n_high = n_master - xover;
        let n_low = n_high.div_ceil(2);
        let mut tables = Self {
            k0,
            kx: master[xover] as usize,
            m: (master[n_master] - master[xover]) as usize,
            n: [n_low, n_high],
            low: [0; 65],
            high: [0; 65],
            n_q: 1,
            noise: [0; 6],
            n_lim: 0,
            limiter: [0; 64],
            patches: 0,
            patch_bands: [0; MAX_PATCHES + 1],
            patch_start: [0; MAX_PATCHES + 1],
        };
        // Bandes SBR et bandes d'enveloppe bornées à 48 (tableaux de la norme).
        if tables.kx + tables.m > 64 || tables.kx > 32 || tables.m > 48 || n_high > 48 || tables.k0 > 32 {
            return None;
        }
        for (target, &band) in tables.high.iter_mut().zip(&master[xover..=n_master]) {
            *target = band as u8;
        }
        tables.low[0] = tables.high[0];
        let odd = n_high & 1;
        for k in 1..=n_low {
            tables.low[k] = tables.high[2 * k - odd];
        }
        let n_q = lrint(f32::from(params.noise_bands) * (k2 as f32 / tables.kx as f32).log2()).max(1) as usize;
        if n_q > 5 {
            return None;
        }
        tables.n_q = n_q;
        tables.noise[0] = tables.low[0];
        let mut index = 0;
        for k in 1..=n_q {
            index += (n_low - index) / (n_q + 1 - k);
            tables.noise[k] = tables.low[index];
        }
        tables.make_patches(&master[..=n_master], rate)?;
        tables.make_limiter(limiter_bands);
        Some(tables)
    }

    /// Bornes des bandes d'enveloppe en résolution `resolution` (0 basse, 1 haute).
    pub(crate) fn bands(&self, resolution: usize) -> &[u8] {
        let table = if resolution == 0 { &self.low } else { &self.high };
        &table[..=self.n[resolution.min(1)]]
    }

    /// Patchs : copies des sous-bandes basses vers les bandes SBR (4.6.18.6.3).
    fn make_patches(&mut self, master: &[i32], rate: u32) -> Option<()> {
        let n_master = master.len() - 1;
        let k0 = self.k0 as i32;
        let (kx, end) = (self.kx as i32, (self.kx + self.m) as i32);
        let goal = ((1000u32 << 11) + (rate >> 1)) / rate;
        let mut k = if (goal as i32) < end {
            master.iter().position(|&band| band >= goal as i32).unwrap_or(n_master)
        } else {
            n_master
        };
        let (mut msb, mut usb) = (k0, kx);
        let (mut last_k, mut last_msb) = (usize::MAX, -1);
        self.patches = 0;
        loop {
            if k == last_k && msb == last_msb {
                return None;
            }
            last_k = k;
            last_msb = msb;
            let mut index = k;
            let (mut sb, mut odd);
            loop {
                sb = master[index];
                odd = (sb + k0) & 1;
                if sb <= k0 - 1 + msb - odd {
                    break;
                }
                index = index.checked_sub(1)?;
            }
            if self.patches >= MAX_PATCHES {
                return None;
            }
            let count = (sb - usb).max(0);
            self.patch_bands[self.patches] = count as u8;
            self.patch_start[self.patches] = u8::try_from(k0 - odd - count).ok()?;
            if count > 0 {
                usb = sb;
                msb = sb;
                self.patches += 1;
            } else {
                msb = kx;
            }
            if master[k] - sb < 3 {
                k = n_master;
            }
            if sb == end {
                break;
            }
        }
        if self.patches > 1 && self.patch_bands[self.patches - 1] < 3 {
            self.patches -= 1;
        }
        Some(())
    }

    /// Bandes du limiteur (4.6.18.3.2.3) : bandes basses et bornes de patchs, fusionnées si
    /// plus proches que `0,49 / bandes par octave` octave.
    pub(crate) fn make_limiter(&mut self, limiter_bands: u8) {
        let n_low = self.n[0];
        if limiter_bands == 0 {
            self.limiter[0] = self.low[0];
            self.limiter[1] = self.low[n_low];
            self.n_lim = 1;
            return;
        }
        // 2^(0,49 / 1,2), 2^(0,49 / 2), 2^(0,49 / 3).
        const WARP: [f32; 3] = [1.327_151_8, 1.185_092_8, 1.119_871_6];
        let warp = WARP[usize::from(limiter_bands.min(3)) - 1];
        let mut borders = [0u8; MAX_PATCHES + 1];
        borders[0] = self.kx as u8;
        for k in 1..=self.patches {
            borders[k] = borders[k - 1] + self.patch_bands[k - 1];
        }
        let borders = &borders[..=self.patches];
        let total = n_low + self.patches;
        self.limiter[..=n_low].copy_from_slice(&self.low[..=n_low]);
        if self.patches > 1 {
            self.limiter[n_low + 1..total].copy_from_slice(&borders[1..self.patches]);
        }
        self.limiter[..total].sort_unstable();
        let mut n_lim = total - 1;
        let (mut out, mut input) = (0, 1);
        while out < n_lim {
            let (current, candidate) = (self.limiter[out], self.limiter[input]);
            if f32::from(candidate) >= f32::from(current) * warp {
                out += 1;
                self.limiter[out] = candidate;
                input += 1;
            } else if candidate == current || !borders.contains(&candidate) {
                input += 1;
                n_lim -= 1;
            } else if !borders.contains(&current) {
                self.limiter[out] = candidate;
                input += 1;
                n_lim -= 1;
            } else {
                out += 1;
                self.limiter[out] = candidate;
                input += 1;
            }
        }
        self.n_lim = n_lim;
    }
}

#[cfg(test)]
#[path = "aac_sbr_freq_tests.rs"]
mod tests;
