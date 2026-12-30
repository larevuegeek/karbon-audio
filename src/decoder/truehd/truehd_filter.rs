//! Prédiction d'un canal : un filtre sur les échantillons passés (« FIR »), un autre sur
//! l'écart entre échantillon et prédiction (« IIR »).

pub(crate) const MAX_FIR_ORDER: usize = 8;
pub(crate) const MAX_IIR_ORDER: usize = 4;
/// Échantillons d'une unité d'accès à 192 kHz.
pub(crate) const MAX_FRAMES: usize = 160;

/// Coefficients et passé du plus récent au plus ancien.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Filter<const MAX: usize> {
    pub order: usize,
    pub shift: u32,
    pub coefficients: [i32; MAX],
    pub history: [i32; MAX],
}

impl<const MAX: usize> Default for Filter<MAX> {
    fn default() -> Self {
        Self {
            order: 0,
            shift: 0,
            coefficients: [0; MAX],
            history: [0; MAX],
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Predictor {
    pub fir: Filter<MAX_FIR_ORDER>,
    pub iir: Filter<MAX_IIR_ORDER>,
}

impl Predictor {
    /// Remplace les résidus par les échantillons. `mask` efface les bits sous le pas de
    /// quantification.
    pub fn run(&mut self, samples: &mut [i32], mask: i32) {
        if self.iir.order != 0 {
            return self.run_iir(samples, mask);
        }
        match self.fir.order {
            0 => self.run_fir::<0>(samples, mask),
            1 => self.run_fir::<1>(samples, mask),
            2 => self.run_fir::<2>(samples, mask),
            3 => self.run_fir::<3>(samples, mask),
            4 => self.run_fir::<4>(samples, mask),
            5 => self.run_fir::<5>(samples, mask),
            6 => self.run_fir::<6>(samples, mask),
            7 => self.run_fir::<7>(samples, mask),
            _ => self.run_fir::<8>(samples, mask),
        }
    }

    fn run_fir<const ORDER: usize>(&mut self, samples: &mut [i32], mask: i32) {
        let shift = self.fir.shift;
        // Passé suivi du présent, du plus ancien au plus récent.
        let mut line = [0i32; MAX_FIR_ORDER + MAX_FRAMES];
        for (past, &value) in line[..MAX_FIR_ORDER]
            .iter_mut()
            .rev()
            .zip(&self.fir.history)
        {
            *past = value;
        }
        let mut coefficients = [0i64; ORDER];
        for (reversed, &value) in coefficients.iter_mut().rev().zip(&self.fir.coefficients) {
            *reversed = i64::from(value);
        }
        let mut last_accumulator = [0i32; MAX_IIR_ORDER];
        let count = samples.len();
        for (index, sample) in samples.iter_mut().enumerate() {
            let window: &[i32] = &line[MAX_FIR_ORDER + index - ORDER..MAX_FIR_ORDER + index];
            let sum: i64 = window
                .iter()
                .zip(&coefficients)
                .map(|(&past, &c)| i64::from(past) * c)
                .sum();
            let prediction = (sum >> shift) as i32;
            *sample = prediction.wrapping_add(*sample) & mask;
            line[MAX_FIR_ORDER + index] = *sample;
            last_accumulator[index & 3] = sample.wrapping_sub(prediction);
        }
        for (past, &value) in self
            .fir
            .history
            .iter_mut()
            .zip(line[..MAX_FIR_ORDER + count].iter().rev())
        {
            *past = value;
        }
        // Un filtre IIR peut suivre au bloc suivant : son passé reste à jour.
        for back in (1..=count.min(MAX_IIR_ORDER)).rev() {
            self.iir.history.rotate_right(1);
            self.iir.history[0] = last_accumulator[(count - back) & 3];
        }
    }

    fn run_iir(&mut self, samples: &mut [i32], mask: i32) {
        let Self { fir, iir } = self;
        for sample in samples {
            let sum = fir.sum().wrapping_add(iir.sum());
            let prediction = (sum >> fir.shift) as i32;
            *sample = prediction.wrapping_add(*sample) & mask;
            fir.push(*sample);
            iir.push(sample.wrapping_sub(prediction));
        }
    }
}

impl<const MAX: usize> Filter<MAX> {
    fn sum(&self) -> i64 {
        self.coefficients[..self.order]
            .iter()
            .zip(&self.history)
            .map(|(&coefficient, &past)| i64::from(coefficient) * i64::from(past))
            .sum()
    }

    fn push(&mut self, value: i32) {
        self.history.copy_within(..MAX - 1, 1);
        self.history[0] = value;
    }
}

#[cfg(test)]
#[path = "truehd_filter_tests.rs"]
mod tests;
