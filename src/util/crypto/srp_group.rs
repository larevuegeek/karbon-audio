//! Groupe SRP de 3072 bits (RFC 5054, annexe A) : entiers modulo son nombre premier, en
//! forme de Montgomery et sans branchement sur les valeurs.

use std::sync::OnceLock;

const LIMBS: usize = 48;
pub(super) const BYTES: usize = LIMBS * 8;
pub(super) const GENERATOR: u8 = 5;

/// Nombre premier du groupe, mots petit-boutistes.
const PRIME: [u64; LIMBS] = [
    0xFFFF_FFFF_FFFF_FFFF,
    0x4B82_D120_A93A_D2CA,
    0x43DB_5BFC_E0FD_108E,
    0x08E2_4FA0_74E5_AB31,
    0x7709_88C0_BAD9_46E2,
    0xBBE1_1757_7A61_5D6C,
    0x521F_2B18_177B_200C,
    0xD876_0273_3EC8_6A64,
    0xF12F_FA06_D98A_0864,
    0xCEE3_D226_1AD2_EE6B,
    0x1E8C_94E0_4A25_619D,
    0xABF5_AE8C_DB09_33D7,
    0xB397_0F85_A6E1_E4C7,
    0x8AEA_7157_5D06_0C7D,
    0xECFB_8504_58DB_EF0A,
    0xA855_21AB_DF1C_BA64,
    0xAD33_170D_0450_7A33,
    0x1572_8E5A_8AAA_C42D,
    0x15D2_2618_98FA_0510,
    0x3995_497C_EA95_6AE5,
    0xDE2B_CBF6_9558_1718,
    0xB5C5_5DF0_6F4C_52C9,
    0x9B27_83A2_EC07_A28F,
    0xE39E_772C_180E_8603,
    0x3290_5E46_2E36_CE3B,
    0xF174_6C08_CA18_217C,
    0x670C_354E_4ABC_9804,
    0x9ED5_2907_7096_966D,
    0x1C62_F356_2085_52BB,
    0x8365_5D23_DCA3_AD96,
    0x6916_3FA8_FD24_CF5F,
    0x98DA_4836_1C55_D39A,
    0xC200_7CB8_A163_BF05,
    0x4928_6651_ECE4_5B3D,
    0xAE9F_2411_7C4B_1FE6,
    0xEE38_6BFB_5A89_9FA5,
    0x0BFF_5CB6_F406_B7ED,
    0xF44C_42E9_A637_ED6B,
    0xE485_B576_625E_7EC6,
    0x4FE1_356D_6D51_C245,
    0x302B_0A6D_F25F_1437,
    0xEF95_19B3_CD3A_431B,
    0x514A_0879_8E34_04DD,
    0x020B_BEA6_3B13_9B22,
    0x2902_4E08_8A67_CC74,
    0xC4C6_628B_80DC_1CD1,
    0xC90F_DAA2_2168_C234,
    0xFFFF_FFFF_FFFF_FFFF,
];

/// Entier sous le nombre premier, multiplié par R = 2³⁰⁷².
#[derive(Clone)]
pub(super) struct Residue([u64; LIMBS]);

/// Nombre premier, grand-boutiste.
pub(super) fn prime_bytes() -> [u8; BYTES] {
    to_be_bytes(&PRIME)
}

fn to_be_bytes(limbs: &[u64; LIMBS]) -> [u8; BYTES] {
    let mut out = [0u8; BYTES];
    out.as_chunks_mut::<8>().0.iter_mut().zip(limbs.iter().rev()).for_each(|(bytes, limb)| *bytes = limb.to_be_bytes());
    out
}

/// `value` − premier si elle le dépasse (ou si `carry`), sinon `value`.
fn reduced(value: &[u64; LIMBS], carry: bool) -> [u64; LIMBS] {
    let mut less = [0u64; LIMBS];
    let mut borrow = false;
    for ((slot, &limb), prime) in less.iter_mut().zip(value).zip(PRIME) {
        let (first, under) = limb.overflowing_sub(prime);
        let (second, again) = first.overflowing_sub(u64::from(borrow));
        (*slot, borrow) = (second, under | again);
    }
    let mask = std::hint::black_box(0u64.wrapping_sub(u64::from(carry | !borrow)));
    less.iter_mut().zip(value).for_each(|(less, limb)| *less = (*less & mask) | (limb & !mask));
    less
}

fn sum(a: &[u64; LIMBS], b: &[u64; LIMBS]) -> [u64; LIMBS] {
    let mut out = [0u64; LIMBS];
    let mut carry = 0u128;
    for ((slot, &x), &y) in out.iter_mut().zip(a).zip(b) {
        let total = u128::from(x) + u128::from(y) + carry;
        *slot = total as u64;
        carry = total >> 64;
    }
    reduced(&out, carry != 0)
}

/// a·b/R modulo le premier (méthode CIOS). Le mot bas du premier vaut 2⁶⁴ − 1 : son
/// inverse opposé vaut 1.
fn montgomery(a: &[u64; LIMBS], b: &[u64; LIMBS]) -> [u64; LIMBS] {
    let mut t = [0u64; LIMBS];
    let mut top = 0u64;
    for &a in a {
        let mut carry = 0u128;
        for (slot, &b) in t.iter_mut().zip(b) {
            let total = u128::from(*slot) + u128::from(a) * u128::from(b) + carry;
            *slot = total as u64;
            carry = total >> 64;
        }
        let high = u128::from(top) + carry;
        let factor = u128::from(t[0]);
        let mut carry = (factor + factor * u128::from(PRIME[0])) >> 64;
        for index in 1..LIMBS {
            let total = u128::from(t[index]) + factor * u128::from(PRIME[index]) + carry;
            t[index - 1] = total as u64;
            carry = total >> 64;
        }
        let total = high + carry;
        t[LIMBS - 1] = total as u64;
        top = (total >> 64) as u64;
    }
    reduced(&t, top != 0)
}

/// R² modulo le premier : 2 doublé jusqu'à 2^(2 × 3072).
fn r_squared() -> &'static [u64; LIMBS] {
    static SQUARE: OnceLock<[u64; LIMBS]> = OnceLock::new();
    SQUARE.get_or_init(|| {
        let mut value = [0u64; LIMBS];
        value[0] = 1;
        for _ in 0..2 * 64 * LIMBS {
            value = sum(&value, &value);
        }
        value
    })
}

impl Residue {
    fn from_limbs(limbs: &[u64; LIMBS]) -> Self {
        Self(montgomery(limbs, r_squared()))
    }

    pub(super) fn small(value: u8) -> Self {
        let mut limbs = [0u64; LIMBS];
        limbs[0] = u64::from(value);
        Self::from_limbs(&limbs)
    }

    /// Entier grand-boutiste ; `None` au-delà du premier, ou de 384 octets.
    pub(super) fn from_be_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > BYTES {
            return None;
        }
        let mut padded = [0u8; BYTES];
        padded[BYTES - bytes.len()..].copy_from_slice(bytes);
        let mut limbs = [0u64; LIMBS];
        limbs.iter_mut().zip(padded.as_chunks::<8>().0.iter().rev()).for_each(|(limb, bytes)| *limb = u64::from_be_bytes(*bytes));
        (reduced(&limbs, false) == limbs).then(|| Self::from_limbs(&limbs))
    }

    pub(super) fn to_be_bytes(&self) -> [u8; BYTES] {
        let mut one = [0u64; LIMBS];
        one[0] = 1;
        to_be_bytes(&montgomery(&self.0, &one))
    }

    pub(super) fn is_zero(&self) -> bool {
        self.0.iter().all(|&limb| limb == 0)
    }

    pub(super) fn mul(&self, other: &Self) -> Self {
        Self(montgomery(&self.0, &other.0))
    }

    #[cfg(test)]
    pub(super) fn add(&self, other: &Self) -> Self {
        Self(sum(&self.0, &other.0))
    }

    pub(super) fn sub(&self, other: &Self) -> Self {
        // premier − other, qui ne passe pas sous zéro, puis la somme.
        let mut opposite = [0u64; LIMBS];
        let mut borrow = false;
        for ((slot, prime), &limb) in opposite.iter_mut().zip(PRIME).zip(&other.0) {
            let (first, under) = prime.overflowing_sub(limb);
            let (second, again) = first.overflowing_sub(u64::from(borrow));
            (*slot, borrow) = (second, under | again);
        }
        Self(sum(&self.0, &reduced(&opposite, false)))
    }

    /// Puissance d'exposant secret, grand-boutiste : autant de produits quels que soient ses bits.
    pub(super) fn power(&self, exponent: &[u8]) -> Self {
        let mut result = Self::small(1).0;
        for byte in exponent {
            for bit in (0..8).rev() {
                result = montgomery(&result, &result);
                let more = montgomery(&result, &self.0);
                let mask = std::hint::black_box(0u64.wrapping_sub(u64::from(byte >> bit & 1)));
                result.iter_mut().zip(more).for_each(|(limb, more)| *limb = (*limb & !mask) | (more & mask));
            }
        }
        Self(result)
    }
}
