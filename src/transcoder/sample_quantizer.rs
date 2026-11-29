//! Passage aux entiers de la profondeur visée.
//! Sans perte quand c'est possible (élargissement : simple décalage) ; sinon dither TPDF
//! (somme de deux bruits uniformes, ±1 LSB) avant l'arrondi, pour que l'erreur de
//! quantification reste un bruit blanc décorrélé du signal plutôt qu'une distorsion.

pub struct SampleQuantizer {
    bits: u8,
    state: u32,
}

impl SampleQuantizer {
    pub fn new(bits: u8) -> Self {
        Self {
            bits,
            state: 0x9E37_79B9,
        }
    }

    pub fn bits(&self) -> u8 {
        self.bits
    }

    #[inline(always)]
    fn uniform(&mut self) -> f32 {
        // xorshift32 : suffisant pour un bruit de dither, sans dépendance.
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        (self.state >> 8) as f32 * (1.0 / 16_777_216.0) - 0.5
    }

    fn limits(&self) -> (i64, i64) {
        let maximum = (1i64 << (self.bits - 1)) - 1;
        (-maximum - 1, maximum)
    }

    /// Flottants normalisés [-1, 1] → entiers, avec dither TPDF et écrêtage.
    pub fn from_float(&mut self, input: &[f32], output: &mut Vec<i32>) {
        let scale = (1u64 << (self.bits - 1)) as f32;
        let (minimum, maximum) = self.limits();
        // À 32 bits, l'arrondi du flottant domine : le dither n'aurait plus de sens.
        let dither = self.bits <= 24;
        output.clear();
        output.reserve(input.len());
        for &value in input {
            let noise = if dither { self.uniform() + self.uniform() } else { 0.0 };
            let scaled = f64::from(value * scale + noise).round() as i64;
            output.push(scaled.clamp(minimum, maximum) as i32);
        }
    }

    /// Entiers de `source_bits` → entiers de la profondeur visée.
    pub fn from_int(&mut self, input: &[i32], source_bits: u8, output: &mut Vec<i32>) {
        output.clear();
        output.reserve(input.len());
        if source_bits <= self.bits {
            // Élargissement exact : aucun bit perdu.
            let shift = u32::from(self.bits - source_bits);
            output.extend(input.iter().map(|&value| value << shift));
            return;
        }
        let shift = u32::from(source_bits - self.bits);
        let scale = 1.0 / (1u64 << shift) as f64;
        let (minimum, maximum) = self.limits();
        for &value in input {
            let noise = f64::from(self.uniform() + self.uniform());
            let scaled = (f64::from(value) * scale + noise).round() as i64;
            output.push(scaled.clamp(minimum, maximum) as i32);
        }
    }
}
