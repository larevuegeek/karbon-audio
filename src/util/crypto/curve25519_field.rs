//! Entiers modulo 2²⁵⁵ − 19, en cinq mots de 51 bits ; aucun branchement sur les valeurs.

const LIMB: u64 = (1 << 51) - 1;

/// Mots tenus sous 2⁵² entre deux opérations.
#[derive(Clone, Copy)]
pub(super) struct Field([u64; 5]);

impl Field {
    pub(super) const ZERO: Self = Self([0; 5]);
    pub(super) const ONE: Self = Self::small(1);

    pub(super) const fn small(value: u32) -> Self {
        Self([value as u64, 0, 0, 0, 0])
    }

    /// Petit-boutiste ; le bit de poids fort est ignoré (RFC 7748 §5).
    pub(super) fn from_bytes(bytes: &[u8; 32]) -> Self {
        let mut words = [0u64; 5];
        for (word, chunk) in words.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*chunk);
        }
        let mut limbs = [0u64; 5];
        for (index, limb) in limbs.iter_mut().enumerate() {
            let bit = index * 51;
            let (word, shift) = (bit / 64, bit % 64);
            let wide = u128::from(words[word]) | u128::from(words[word + 1]) << 64;
            *limb = (wide >> shift) as u64 & LIMB;
        }
        Self(limbs)
    }

    /// Écriture unique, réduite sous 2²⁵⁵ − 19.
    pub(super) fn to_bytes(self) -> [u8; 32] {
        let mut limbs = self.carried().carried().0;
        // Une unité de plus que le module au plus : retirée si h + 19 dépasse 2²⁵⁵.
        let over = limbs.iter().fold(19, |carry, limb| (limb + carry) >> 51);
        let mut carry = 19 * over;
        for limb in &mut limbs {
            let sum = *limb + carry;
            *limb = sum & LIMB;
            carry = sum >> 51;
        }
        let mut out = [0u8; 32];
        let mut held = 0u128;
        let (mut bits, mut at) = (0, 0);
        for limb in limbs {
            held |= u128::from(limb) << bits;
            bits += 51;
            while bits >= 8 {
                out[at] = held as u8;
                held >>= 8;
                bits -= 8;
                at += 1;
            }
        }
        out[at] = held as u8;
        out
    }

    fn carried(self) -> Self {
        let mut limbs = self.0;
        let mut carry = 0;
        for limb in &mut limbs {
            let sum = *limb + carry;
            *limb = sum & LIMB;
            carry = sum >> 51;
        }
        limbs[0] += 19 * carry;
        Self(limbs)
    }

    pub(super) fn add(self, other: Self) -> Self {
        let mut limbs = self.0;
        limbs.iter_mut().zip(other.0).for_each(|(limb, add)| *limb += add);
        Self(limbs).carried()
    }

    pub(super) fn sub(self, other: Self) -> Self {
        // 16 fois le module d'abord : aucun mot ne passe sous zéro.
        const BIAS: [u64; 5] = [16 * (LIMB - 18), 16 * LIMB, 16 * LIMB, 16 * LIMB, 16 * LIMB];
        let mut limbs = self.0;
        for ((limb, bias), take) in limbs.iter_mut().zip(BIAS).zip(other.0) {
            *limb = *limb + bias - take;
        }
        Self(limbs).carried()
    }

    pub(super) fn negated(self) -> Self {
        Self::ZERO.sub(self)
    }

    pub(super) fn mul(self, other: Self) -> Self {
        // Au-delà de 2²⁵⁵, un mot revient multiplié par 19.
        let mut wide = [0u128; 5];
        for (i, &a) in self.0.iter().enumerate() {
            for (j, &b) in other.0.iter().enumerate() {
                let folded = if i + j >= 5 { 19 * b } else { b };
                wide[(i + j) % 5] += u128::from(a) * u128::from(folded);
            }
        }
        let mut limbs = [0u64; 5];
        let mut carry = 0u128;
        for (limb, value) in limbs.iter_mut().zip(wide) {
            let sum = value + carry;
            *limb = sum as u64 & LIMB;
            carry = sum >> 51;
        }
        let sum = u128::from(limbs[0]) + 19 * carry;
        limbs[0] = sum as u64 & LIMB;
        limbs[1] += (sum >> 51) as u64;
        Self(limbs)
    }

    pub(super) fn square(self) -> Self {
        self.mul(self)
    }

    /// Puissance d'exposant public, grand-boutiste.
    fn power(self, exponent: &[u8; 32]) -> Self {
        let mut result = Self::ONE;
        for bit in (0..256).rev() {
            result = result.square();
            if exponent[31 - bit / 8] >> (bit % 8) & 1 == 1 {
                result = result.mul(self);
            }
        }
        result
    }

    /// Inverse (x^(p−2)) ; zéro donne zéro.
    pub(super) fn inverted(self) -> Self {
        let mut exponent = [0xFF; 32];
        (exponent[0], exponent[31]) = (0x7F, 0xEB);
        self.power(&exponent)
    }

    /// x^((p−5)/8), pour les racines carrées (RFC 8032 §5.1.3).
    pub(super) fn power_for_root(self) -> Self {
        let mut exponent = [0xFF; 32];
        (exponent[0], exponent[31]) = (0x0F, 0xFD);
        self.power(&exponent)
    }

    /// Racine carrée de −1 : 2^((p−1)/4).
    pub(super) fn root_of_minus_one() -> Self {
        let mut exponent = [0xFF; 32];
        (exponent[0], exponent[31]) = (0x1F, 0xFB);
        Self::small(2).power(&exponent)
    }

    pub(super) fn equals(self, other: Self) -> bool {
        super::constant_time::equal(&self.to_bytes(), &other.to_bytes())
    }

    pub(super) fn is_odd(self) -> bool {
        self.to_bytes()[0] & 1 == 1
    }

    /// `other` si `choose`, sinon `self`, sans branchement.
    pub(super) fn select(self, other: Self, choose: bool) -> Self {
        let mask = std::hint::black_box(0u64.wrapping_sub(u64::from(choose)));
        let mut limbs = self.0;
        limbs.iter_mut().zip(other.0).for_each(|(limb, value)| *limb = (*limb & !mask) | (value & mask));
        Self(limbs)
    }
}
