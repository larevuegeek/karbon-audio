//! Signatures Ed25519 (RFC 8032) : identités échangées à l'association.

use super::curve25519_field::Field;
use super::sha512::sha512;
use std::sync::OnceLock;

/// Ordre du groupe, mots petit-boutistes : 2²⁵² + 27742317777372353535851937790883648493.
const ORDER: [u64; 4] = [0x5812_631A_5CF5_D3ED, 0x14DE_F9DE_A2F7_9CD6, 0, 0x1000_0000_0000_0000];

/// Point de la courbe −x² + y² = 1 + d·x²·y², coordonnées étendues (x·y = t·z).
#[derive(Clone, Copy)]
struct Point {
    x: Field,
    y: Field,
    z: Field,
    t: Field,
}

struct Curve {
    d: Field,
    root_of_minus_one: Field,
    base: Point,
}

/// Constantes de la courbe, calculées une fois à partir de leur définition.
fn curve() -> &'static Curve {
    static CURVE: OnceLock<Curve> = OnceLock::new();
    CURVE.get_or_init(|| {
        let d = Field::small(121_665).negated().mul(Field::small(121_666).inverted());
        let root_of_minus_one = Field::root_of_minus_one();
        // y = 4/5, x pair.
        let y = Field::small(4).mul(Field::small(5).inverted());
        let base = Point::with_y(y, false, d, root_of_minus_one).unwrap_or(Point::NEUTRAL);
        Curve { d, root_of_minus_one, base }
    })
}

impl Point {
    const NEUTRAL: Self = Self { x: Field::ZERO, y: Field::ONE, z: Field::ONE, t: Field::ZERO };

    /// Point d'ordonnée `y`, d'abscisse impaire ou non (RFC 8032 §5.1.3).
    fn with_y(y: Field, odd: bool, d: Field, root_of_minus_one: Field) -> Option<Self> {
        let yy = y.square();
        let (u, v) = (yy.sub(Field::ONE), d.mul(yy).add(Field::ONE));
        let v3 = v.square().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v3.square()).mul(v).power_for_root());
        let check = v.mul(x.square());
        if !check.equals(u) {
            if !check.equals(u.negated()) {
                return None;
            }
            x = x.mul(root_of_minus_one);
        }
        if x.equals(Field::ZERO) && odd {
            return None;
        }
        if x.is_odd() != odd {
            x = x.negated();
        }
        Some(Self { x, y, z: Field::ONE, t: x.mul(y) })
    }

    fn from_bytes(bytes: &[u8; 32]) -> Option<Self> {
        let mut plain = *bytes;
        plain[31] &= 0x7F;
        let y = Field::from_bytes(&plain);
        // Une seule écriture est admise par point.
        if y.to_bytes() != plain {
            return None;
        }
        let curve = curve();
        Self::with_y(y, bytes[31] >> 7 == 1, curve.d, curve.root_of_minus_one)
    }

    fn to_bytes(self) -> [u8; 32] {
        let inverse = self.z.inverted();
        let mut bytes = self.y.mul(inverse).to_bytes();
        bytes[31] |= u8::from(self.x.mul(inverse).is_odd()) << 7;
        bytes
    }

    /// Addition valable pour tous les points, doublement compris (RFC 8032 §5.1.4).
    fn add(self, other: Self, d: Field) -> Self {
        let a = self.y.sub(self.x).mul(other.y.sub(other.x));
        let b = self.y.add(self.x).mul(other.y.add(other.x));
        let c = self.t.mul(other.t).mul(d.add(d));
        let zz = self.z.mul(other.z);
        let dd = zz.add(zz);
        let (e, f, g, h) = (b.sub(a), dd.sub(c), dd.add(c), b.add(a));
        Self { x: e.mul(f), y: g.mul(h), z: f.mul(g), t: e.mul(h) }
    }

    fn negated(self) -> Self {
        Self { x: self.x.negated(), t: self.t.negated(), ..self }
    }

    /// `scalar`·self (petit-boutiste) ; l'addition est toujours faite, gardée ou non.
    fn multiplied(self, scalar: &[u8; 32]) -> Self {
        let d = curve().d;
        let mut result = Self::NEUTRAL;
        for bit in (0..256).rev() {
            result = result.add(result, d);
            let more = result.add(self, d);
            let set = scalar[bit / 8] >> (bit % 8) & 1 == 1;
            result = Self { x: result.x.select(more.x, set), y: result.y.select(more.y, set), z: result.z.select(more.z, set), t: result.t.select(more.t, set) };
        }
        result
    }
}

// ----- Entiers modulo l'ordre du groupe -----

/// Mots petit-boutistes ramenés sous l'ordre du groupe, bit à bit et sans branchement.
fn reduced(words: &[u64; 8]) -> [u8; 32] {
    let mut rest = [0u64; 4];
    for bit in (0..512).rev() {
        let mut carry = words[bit / 64] >> (bit % 64) & 1;
        for word in &mut rest {
            let next = *word >> 63;
            *word = *word << 1 | carry;
            carry = next;
        }
        let mut less = [0u64; 4];
        let mut borrow = false;
        for ((slot, word), order) in less.iter_mut().zip(rest).zip(ORDER) {
            let (first, under) = word.overflowing_sub(order);
            let (second, again) = first.overflowing_sub(u64::from(borrow));
            (*slot, borrow) = (second, under | again);
        }
        let mask = std::hint::black_box(0u64.wrapping_sub(u64::from(!borrow)));
        rest.iter_mut().zip(less).for_each(|(word, less)| *word = (*word & !mask) | (less & mask));
    }
    let mut out = [0u8; 32];
    out.as_chunks_mut::<8>().0.iter_mut().zip(rest).for_each(|(bytes, word)| *bytes = word.to_le_bytes());
    out
}

fn words<const N: usize>(bytes: &[u8]) -> [u64; N] {
    let mut words = [0u64; N];
    words.iter_mut().zip(bytes.as_chunks::<8>().0).for_each(|(word, bytes)| *word = u64::from_le_bytes(*bytes));
    words
}

/// a·b + c modulo l'ordre du groupe.
fn multiply_add(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let (a, b, c) = (words::<4>(a), words::<4>(b), words::<4>(c));
    let mut wide = [0u64; 8];
    wide[..4].copy_from_slice(&c);
    for (i, a) in a.into_iter().enumerate() {
        let mut carry = 0u128;
        for (j, b) in b.into_iter().enumerate() {
            let sum = u128::from(wide[i + j]) + u128::from(a) * u128::from(b) + carry;
            wide[i + j] = sum as u64;
            carry = sum >> 64;
        }
        for word in &mut wide[i + 4..] {
            let sum = u128::from(*word) + carry;
            *word = sum as u64;
            carry = sum >> 64;
        }
    }
    reduced(&wide)
}

fn hash_scalar(parts: &[&[u8]]) -> [u8; 32] {
    reduced(&words(&sha512(parts)))
}

// ----- Clés et signatures -----

/// Scalaire secret et préfixe tirés de la graine.
fn expand(seed: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let hash = sha512(&[seed]);
    let (mut scalar, mut prefix) = ([0u8; 32], [0u8; 32]);
    scalar.copy_from_slice(&hash[..32]);
    prefix.copy_from_slice(&hash[32..]);
    scalar[0] &= 248;
    scalar[31] = scalar[31] & 127 | 64;
    (scalar, prefix)
}

/// Clé publique de la graine secrète.
pub(crate) fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    curve().base.multiplied(&expand(seed).0).to_bytes()
}

pub(crate) fn sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let (scalar, prefix) = expand(seed);
    let base = curve().base;
    let public = base.multiplied(&scalar).to_bytes();
    let r = hash_scalar(&[&prefix, message]);
    let commitment = base.multiplied(&r).to_bytes();
    let challenge = hash_scalar(&[&commitment, &public, message]);
    let mut signature = [0u8; 64];
    signature[..32].copy_from_slice(&commitment);
    signature[32..].copy_from_slice(&multiply_add(&challenge, &scalar, &r));
    signature
}

#[must_use]
pub(crate) fn verify(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let (mut commitment, mut response) = ([0u8; 32], [0u8; 32]);
    commitment.copy_from_slice(&signature[..32]);
    response.copy_from_slice(&signature[32..]);
    let mut wide = [0u64; 8];
    wide[..4].copy_from_slice(&words::<4>(&response));
    // Une réponse au-delà de l'ordre serait une seconde signature du même message.
    if reduced(&wide) != response {
        return false;
    }
    let Some(key) = Point::from_bytes(public) else { return false };
    let challenge = hash_scalar(&[&commitment, public, message]);
    let left = curve().base.multiplied(&response);
    let expected = left.add(key.negated().multiplied(&challenge), curve().d);
    super::constant_time::equal(&expected.to_bytes(), &commitment)
}

#[cfg(test)]
#[path = "ed25519_tests.rs"]
mod tests;
