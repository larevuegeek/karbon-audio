//! X25519 (RFC 7748) : secret partagé de l'association vérifiée.

use super::curve25519_field::Field;

const BASE: [u8; 32] = {
    let mut base = [0; 32];
    base[0] = 9;
    base
};

/// Clé publique de `secret`.
pub(crate) fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    multiply(secret, &BASE)
}

/// Secret partagé ; `None` si la clé publique reçue le rend nul (point de petit ordre).
pub(crate) fn shared_secret(secret: &[u8; 32], public: &[u8; 32]) -> Option<[u8; 32]> {
    let shared = multiply(secret, public);
    (!super::constant_time::equal(&shared, &[0; 32])).then_some(shared)
}

/// Échelle de Montgomery de la RFC 7748 §5.
fn multiply(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut scalar = *scalar;
    scalar[0] &= 248;
    scalar[31] = scalar[31] & 127 | 64;
    let x1 = Field::from_bytes(point);
    let (mut x2, mut z2, mut x3, mut z3) = (Field::ONE, Field::ZERO, x1, Field::ONE);
    let mut swapped = false;
    for bit in (0..255).rev() {
        let set = scalar[bit / 8] >> (bit % 8) & 1 == 1;
        let swap = set ^ swapped;
        swapped = set;
        (x2, x3) = (x2.select(x3, swap), x3.select(x2, swap));
        (z2, z3) = (z2.select(z3, swap), z3.select(z2, swap));
        let (a, b) = (x2.add(z2), x2.sub(z2));
        let (aa, bb) = (a.square(), b.square());
        let e = aa.sub(bb);
        let (da, cb) = (x3.sub(z3).mul(a), x3.add(z3).mul(b));
        x3 = da.add(cb).square();
        z3 = x1.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        z2 = e.mul(aa.add(Field::small(121_665).mul(e)));
    }
    let (x, z) = (x2.select(x3, swapped), z2.select(z3, swapped));
    x.mul(z.inverted()).to_bytes()
}

#[cfg(test)]
#[path = "x25519_tests.rs"]
mod tests;
