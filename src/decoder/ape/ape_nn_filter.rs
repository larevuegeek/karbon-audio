//! Filtre adaptatif « NN » des versions ≥ 3.93 : produit scalaire entre les sorties passées
//! (saturées sur 16 bits) et des coefficients 16 bits, adaptés par le signe de l'entrée
//! (LMS signe-signe). Le pas d'adaptation de chaque sortie s'amortit avec l'âge.
//! Ordres et précisions par niveau (format Monkey's Audio) : normal 16/11, high 64/11,
//! extra high 32/10 puis 256/13, insane 16/11, 256/13 puis 1024 + 256/15.

/// Échantillons traités entre deux recopies de la fenêtre d'historique.
const WINDOW: usize = 512;

/// Filtres appliqués au décodage, dans l'ordre, pour chaque niveau de compression.
pub(super) fn filter_levels(compression: u16) -> &'static [(usize, u32)] {
    match compression {
        2000 => &[(16, 11)],
        3000 => &[(64, 11)],
        4000 => &[(32, 10), (256, 13)],
        5000 => &[(16, 11), (256, 13), (1280, 15)],
        _ => &[],
    }
}

pub(super) struct ApeNnFilter {
    order: usize,
    shift: u32,
    round: i32,
    /// Adaptation à trois niveaux selon la moyenne des sorties (≥ 3.98).
    adaptive_step: bool,
    coefficients: Vec<i16>,
    /// Sorties passées saturées ; `history[position - order..position]` sert au produit.
    history: Vec<i16>,
    /// Pas d'adaptation associés aux sorties passées.
    steps: Vec<i16>,
    position: usize,
    average: i32,
}

#[inline(always)]
fn saturate(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Produit scalaire sur `N` coefficients, puis adaptation de `direction × pas`.
/// Seize accumulateurs indépendants : la boucle se vectorise (SSE2 `pmaddwd`).
#[inline(never)]
fn dot_and_adapt<const N: usize>(
    coefficients: &mut [i16; N],
    history: &[i16; N],
    steps: &[i16; N],
    direction: i16,
) -> i32 {
    const LANES: usize = 16;
    let mut sums = [0i32; LANES];
    for ((coefficients, history), steps) in coefficients
        .as_chunks_mut::<LANES>()
        .0
        .iter_mut()
        .zip(history.as_chunks::<LANES>().0)
        .zip(steps.as_chunks::<LANES>().0)
    {
        for lane in 0..LANES {
            sums[lane] = sums[lane].wrapping_add(i32::from(coefficients[lane]) * i32::from(history[lane]));
            coefficients[lane] = coefficients[lane].wrapping_add(steps[lane].wrapping_mul(direction));
        }
    }
    sums.iter().fold(0, |total: i32, &sum| total.wrapping_add(sum))
}

/// Produit scalaire puis adaptation d'un signe fixé : `STEP` = 1 (pas ajoutés), -1 (pas
/// retranchés) ou 0 (coefficients inchangés). Sans multiplication par la direction.
#[inline(always)]
fn dot_and_step<const N: usize, const STEP: i32>(
    coefficients: &mut [i16; N],
    history: &[i16; N],
    steps: &[i16; N],
) -> i32 {
    const LANES: usize = 16;
    let mut sums = [0i32; LANES];
    for ((coefficients, history), steps) in coefficients
        .as_chunks_mut::<LANES>()
        .0
        .iter_mut()
        .zip(history.as_chunks::<LANES>().0)
        .zip(steps.as_chunks::<LANES>().0)
    {
        for lane in 0..LANES {
            sums[lane] = sums[lane].wrapping_add(i32::from(coefficients[lane]) * i32::from(history[lane]));
            if STEP > 0 {
                coefficients[lane] = coefficients[lane].wrapping_add(steps[lane]);
            } else if STEP < 0 {
                coefficients[lane] = coefficients[lane].wrapping_sub(steps[lane]);
            }
        }
    }
    sums.iter().fold(0, |total: i32, &sum| total.wrapping_add(sum))
}

/// Ordres longs (256 et plus) : une boucle par direction, plus rapide que la multiplication
/// (le branchement, une fois par appel, coûte peu devant la longueur du produit).
#[inline(never)]
fn dot_and_adapt_long<const N: usize>(
    coefficients: &mut [i16; N],
    history: &[i16; N],
    steps: &[i16; N],
    direction: i16,
) -> i32 {
    match direction {
        1 => dot_and_step::<N, 1>(coefficients, history, steps),
        -1 => dot_and_step::<N, -1>(coefficients, history, steps),
        _ => dot_and_step::<N, 0>(coefficients, history, steps),
    }
}

/// Les `N` valeurs qui précèdent `end`.
#[inline(always)]
fn window<const N: usize>(values: &[i16], end: usize) -> &[i16; N] {
    values[end - N..end].try_into().expect("fenêtre de N valeurs")
}

impl ApeNnFilter {
    pub(super) fn new(order: usize, shift: u32, version: u16) -> Self {
        Self {
            order,
            shift,
            round: 1 << (shift - 1),
            adaptive_step: version >= 3980,
            coefficients: vec![0; order],
            history: vec![0; order + WINDOW],
            steps: vec![0; order + WINDOW],
            position: order,
            average: 0,
        }
    }

    /// État initial de chaque trame.
    pub(super) fn reset(&mut self) {
        self.coefficients.fill(0);
        self.history[..self.order].fill(0);
        self.steps[..self.order].fill(0);
        self.position = self.order;
        self.average = 0;
    }

    pub(super) fn apply(&mut self, data: &mut [i32]) {
        match self.order {
            16 => self.run::<16>(data),
            32 => self.run::<32>(data),
            64 => self.run::<64>(data),
            256 => self.run::<256>(data),
            _ => self.run::<1280>(data),
        }
    }

    /// Boucle spécialisée par ordre : tailles connues à la compilation.
    #[inline(never)]
    fn run<const N: usize>(&mut self, data: &mut [i32]) {
        let Ok(coefficients) = <&mut [i16; N]>::try_from(self.coefficients.as_mut_slice()) else {
            return;
        };
        let history = self.history.as_mut_slice();
        let steps = self.steps.as_mut_slice();
        let mut position = self.position;
        let mut average = self.average;
        for value in data.iter_mut() {
            let input = *value;
            // Entrée positive : coefficients diminués du pas ; négative : augmentés.
            let direction = -(input.signum() as i16);
            let (past, deltas) = (window::<N>(history, position), window::<N>(steps, position));
            let dot = if N >= 256 {
                dot_and_adapt_long::<N>(coefficients, past, deltas, direction)
            } else {
                dot_and_adapt::<N>(coefficients, past, deltas, direction)
            };
            // Arrondi sur 32 bits modulaires, comme l'encodeur de référence : un produit scalaire
            // proche de 2^31 déborde (calcul en 64 bits : CRC faux sur certains fichiers « insane »).
            let output = input.wrapping_add(dot.wrapping_add(self.round) >> self.shift);
            *value = output;
            history[position] = saturate(output);
            let magnitude = output.unsigned_abs();
            if self.adaptive_step {
                let step = if magnitude == 0 {
                    0
                } else {
                    let average = i64::from(average);
                    let magnitude = i64::from(magnitude);
                    let step = if magnitude > average * 3 {
                        32
                    } else if magnitude > average + average / 3 {
                        16
                    } else {
                        8
                    };
                    if output < 0 { step } else { -step }
                };
                steps[position] = step;
                average = average.wrapping_add((magnitude.wrapping_sub(average as u32) as i32) / 16);
                steps[position - 1] >>= 1;
                steps[position - 2] >>= 1;
                steps[position - 8] >>= 1;
            } else {
                steps[position] = match output {
                    0 => 0,
                    _ if output < 0 => 4,
                    _ => -4,
                };
                steps[position - 4] >>= 1;
                steps[position - 8] >>= 1;
            }
            position += 1;
            if position == history.len() {
                let tail = history.len() - N;
                history.copy_within(tail.., 0);
                steps.copy_within(tail.., 0);
                position = N;
            }
        }
        self.position = position;
        self.average = average;
    }
}
