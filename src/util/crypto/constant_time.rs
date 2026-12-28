//! Comparaison de secrets sans fuite par la durée.

use std::hint::black_box;

/// Vrai si `a` et `b` sont identiques ; la durée ne dépend que des longueurs.
pub(crate) fn equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let difference = a.iter().zip(b).fold(0u8, |all, (x, y)| black_box(all | (x ^ y)));
    black_box(difference) == 0
}

#[cfg(test)]
#[path = "constant_time_tests.rs"]
mod tests;
