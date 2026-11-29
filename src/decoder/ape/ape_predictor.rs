//! Prédicteurs des versions ≥ 3.93, appliqués après les filtres NN.
//! 3.93–3.94 : ordre 4 sur les différences de la sortie, chaque canal seul.
//! ≥ 3.95 : ordre 4 sur la sortie (étage A) et ordre 5 sur l'autre canal (étage B, après
//! filtre du premier ordre), adaptés par signe ; puis intégrateur `x + 31x/32`.
//! Coefficients initiaux de l'étage A : 360, 317, -109, 98 (format Monkey's Audio).

const INITIAL_A: [i32; 4] = [360, 317, -109, 98];

/// Signe d'une valeur : -1, 0 ou 1.
#[inline(always)]
fn sign(value: i32) -> i32 {
    (value > 0) as i32 - (value < 0) as i32
}

/// Filtre du premier ordre `x + 31x/32` des sorties.
#[inline(always)]
fn integrate(state: i32) -> i32 {
    state.wrapping_mul(31) >> 5
}

/// Étage de prédiction d'un canal, versions ≥ 3.95.
#[derive(Debug, Clone, Copy)]
struct Stage {
    /// Dernière valeur prédite, avant l'intégrateur.
    last: i32,
    /// Sortie de l'intégrateur.
    output: i32,
    /// Dernière entrée de l'étage B (sortie de l'autre canal).
    feed: i32,
    history_a: [i32; 4],
    history_b: [i32; 5],
    coefficients_a: [i32; 4],
    coefficients_b: [i32; 5],
    /// Une prédiction 64 bits a dépassé 32 bits : le mode de calcul change le résultat.
    overflowed: bool,
}

impl Stage {
    const fn new() -> Self {
        Self {
            last: 0,
            output: 0,
            feed: 0,
            history_a: [0; 4],
            history_b: [0; 5],
            coefficients_a: INITIAL_A,
            coefficients_b: [0; 5],
            overflowed: false,
        }
    }

    /// `WIDE` : prédiction sur 64 bits (résolutions ≥ 24 bits), sinon arithmétique 32 bits
    /// modulaire comme l'encodeur de référence.
    #[inline(always)]
    fn step<const WIDE: bool>(&mut self, input: i32, other: i32) -> i32 {
        let a = &mut self.history_a;
        *a = [self.last, self.last.wrapping_sub(a[0]), a[1], a[2]];
        let filtered = other.wrapping_sub(integrate(self.feed));
        self.feed = other;
        let b = &mut self.history_b;
        *b = [filtered, filtered.wrapping_sub(b[0]), b[1], b[2], b[3]];
        let current = if WIDE {
            let mut prediction_a = 0i64;
            for (&value, &coefficient) in a.iter().zip(&self.coefficients_a) {
                prediction_a += i64::from(value) * i64::from(coefficient);
            }
            let mut prediction_b = 0i64;
            for (&value, &coefficient) in b.iter().zip(&self.coefficients_b) {
                prediction_b += i64::from(value) * i64::from(coefficient);
            }
            let prediction = prediction_a + (prediction_b >> 1);
            let narrow = |value: i64| value as i32 as i64 != value;
            self.overflowed |= narrow(prediction_a) || narrow(prediction_b) || narrow(prediction);
            (i64::from(input) + (prediction >> 10)) as i32
        } else {
            let mut prediction_a = 0i32;
            for (&value, &coefficient) in a.iter().zip(&self.coefficients_a) {
                prediction_a = prediction_a.wrapping_add(value.wrapping_mul(coefficient));
            }
            let mut prediction_b = 0i32;
            for (&value, &coefficient) in b.iter().zip(&self.coefficients_b) {
                prediction_b = prediction_b.wrapping_add(value.wrapping_mul(coefficient));
            }
            input.wrapping_add(prediction_a.wrapping_add(prediction_b >> 1) >> 10)
        };
        self.last = current;
        self.output = current.wrapping_add(integrate(self.output));
        let direction = sign(input);
        if direction != 0 {
            for (coefficient, &value) in self.coefficients_a.iter_mut().zip(a.iter()) {
                *coefficient = coefficient.wrapping_add(sign(value) * direction);
            }
            for (coefficient, &value) in self.coefficients_b.iter_mut().zip(b.iter()) {
                *coefficient = coefficient.wrapping_add(sign(value) * direction);
            }
        }
        self.output
    }
}

/// Prédicteur des versions ≥ 3.95 : canal Y (indice 0) puis X (indice 1).
pub(super) struct ApePredictor3950 {
    stages: [Stage; 2],
    wide: bool,
}

impl ApePredictor3950 {
    pub(super) fn new(wide: bool) -> Self {
        Self { stages: [Stage::new(); 2], wide }
    }

    pub(super) fn reset(&mut self) {
        self.stages = [Stage::new(); 2];
    }

    pub(super) fn set_wide(&mut self, wide: bool) {
        self.wide = wide;
    }

    /// Depuis `reset`, un calcul sur 32 bits aurait donné un autre résultat.
    pub(super) fn overflowed(&self) -> bool {
        self.stages.iter().any(|stage| stage.overflowed)
    }

    /// Y dépend de la sortie X précédente, X de la sortie Y courante.
    pub(super) fn decode_stereo(&mut self, y: &mut [i32], x: &mut [i32]) {
        if self.wide {
            self.decode_stereo_with::<true>(y, x);
        } else {
            self.decode_stereo_with::<false>(y, x);
        }
    }

    fn decode_stereo_with<const WIDE: bool>(&mut self, y: &mut [i32], x: &mut [i32]) {
        let [stage_y, stage_x] = &mut self.stages;
        for (y, x) in y.iter_mut().zip(x.iter_mut()) {
            *y = stage_y.step::<WIDE>(*y, stage_x.output);
            *x = stage_x.step::<WIDE>(*x, *y);
        }
    }

    /// Mono : l'étage B ne reçoit que des zéros.
    pub(super) fn decode_mono(&mut self, data: &mut [i32]) {
        let stage = &mut self.stages[0];
        if self.wide {
            for value in data.iter_mut() {
                *value = stage.step::<true>(*value, 0);
            }
        } else {
            for value in data.iter_mut() {
                *value = stage.step::<false>(*value, 0);
            }
        }
    }
}

/// Prédicteur d'un canal, versions 3.93 et 3.94.
#[derive(Debug, Clone, Copy)]
pub(super) struct ApePredictor3930 {
    /// Quatre dernières valeurs prédites, la plus récente d'abord.
    history: [i32; 4],
    coefficients: [i32; 4],
    output: i32,
}

impl ApePredictor3930 {
    pub(super) const fn new() -> Self {
        Self { history: [0; 4], coefficients: INITIAL_A, output: 0 }
    }

    pub(super) fn decode(&mut self, data: &mut [i32]) {
        for value in data.iter_mut() {
            let input = *value;
            let h = self.history;
            let deltas = [h[0], h[0].wrapping_sub(h[1]), h[1].wrapping_sub(h[2]), h[2].wrapping_sub(h[3])];
            let mut prediction = 0i32;
            for (&delta, &coefficient) in deltas.iter().zip(&self.coefficients) {
                prediction = prediction.wrapping_add(delta.wrapping_mul(coefficient));
            }
            let current = input.wrapping_add(prediction >> 9);
            // Ici une différence nulle compte comme positive.
            let direction = sign(input);
            for (coefficient, &delta) in self.coefficients.iter_mut().zip(&deltas) {
                let delta_sign = if delta < 0 { -1 } else { 1 };
                *coefficient = coefficient.wrapping_add(delta_sign * direction);
            }
            self.history = [current, h[0], h[1], h[2]];
            self.output = current.wrapping_add(integrate(self.output));
            *value = self.output;
        }
    }
}
