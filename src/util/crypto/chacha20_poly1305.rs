//! ChaCha20-Poly1305 (RFC 8439) : chiffrement authentifié des paquets et du canal AirPlay 2.

use super::constant_time::equal;

pub(crate) const TAG: usize = 16;
pub(crate) type Key = [u8; 32];
pub(crate) type Nonce = [u8; 12];

/// Nonce des canaux AirPlay : quatre zéros puis le compteur, petit-boutiste.
pub(crate) fn counter_nonce(counter: u64) -> Nonce {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// Chiffre `data` sur place ; rend l'étiquette d'authentification.
pub(crate) fn seal(key: &Key, nonce: &Nonce, associated: &[u8], data: &mut [u8]) -> [u8; TAG] {
    apply_stream(key, nonce, 1, data);
    authenticate(key, nonce, associated, data)
}

/// Vérifie l'étiquette puis déchiffre sur place ; faux (données inchangées) si elle est fausse.
#[must_use]
pub(crate) fn open(key: &Key, nonce: &Nonce, associated: &[u8], data: &mut [u8], tag: &[u8]) -> bool {
    if !equal(&authenticate(key, nonce, associated, data), tag) {
        return false;
    }
    apply_stream(key, nonce, 1, data);
    true
}

// ----- ChaCha20 -----

fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    for (left, right) in [(16, 12), (8, 7)] {
        state[a] = state[a].wrapping_add(state[b]);
        state[d] = (state[d] ^ state[a]).rotate_left(left);
        state[c] = state[c].wrapping_add(state[d]);
        state[b] = (state[b] ^ state[c]).rotate_left(right);
    }
}

fn block(key: &Key, nonce: &Nonce, counter: u32) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&[0x6170_7865, 0x3320_646E, 0x7962_2D32, 0x6B20_6574]);
    for (slot, bytes) in state[4..12].iter_mut().zip(key.as_chunks::<4>().0) {
        *slot = u32::from_le_bytes(*bytes);
    }
    state[12] = counter;
    for (slot, bytes) in state[13..].iter_mut().zip(nonce.as_chunks::<4>().0) {
        *slot = u32::from_le_bytes(*bytes);
    }
    let start = state;
    for _ in 0..10 {
        for column in 0..4 {
            quarter_round(&mut state, column, column + 4, column + 8, column + 12);
        }
        for column in 0..4 {
            quarter_round(&mut state, column, 4 + (column + 1) % 4, 8 + (column + 2) % 4, 12 + (column + 3) % 4);
        }
    }
    let mut out = [0u8; 64];
    for ((bytes, word), initial) in out.as_chunks_mut::<4>().0.iter_mut().zip(state).zip(start) {
        *bytes = word.wrapping_add(initial).to_le_bytes();
    }
    out
}

fn apply_stream(key: &Key, nonce: &Nonce, first: u32, data: &mut [u8]) {
    for (index, chunk) in data.chunks_mut(64).enumerate() {
        let stream = block(key, nonce, first.wrapping_add(index as u32));
        chunk.iter_mut().zip(stream).for_each(|(byte, mask)| *byte ^= mask);
    }
}

// ----- Poly1305 -----

const LIMB: u32 = 0x03FF_FFFF;

/// Accumulateur modulo 2¹³⁰ − 5, en cinq mots de 26 bits.
struct Poly1305 {
    r: [u32; 5],
    h: [u32; 5],
    pad: [u8; 16],
}

/// Entier de 128 bits, plus `high` en tête, en mots de 26 bits.
fn split(bytes: &[u8; 16], high: u32) -> [u32; 5] {
    let value = u128::from_le_bytes(*bytes);
    let mut limbs = [0u32; 5];
    for (index, limb) in limbs.iter_mut().enumerate() {
        *limb = (value >> (26 * index)) as u32 & LIMB;
    }
    limbs[4] |= high << 24;
    limbs
}

impl Poly1305 {
    fn new(key: &Key) -> Self {
        let (mut r, mut pad) = ([0u8; 16], [0u8; 16]);
        r.copy_from_slice(&key[..16]);
        pad.copy_from_slice(&key[16..]);
        let clamped = u128::from_le_bytes(r) & 0x0FFF_FFFC_0FFF_FFFC_0FFF_FFFC_0FFF_FFFF;
        Self { r: split(&clamped.to_le_bytes(), 0), h: [0; 5], pad }
    }

    fn block(&mut self, bytes: &[u8; 16], high: u32) {
        for (limb, add) in self.h.iter_mut().zip(split(bytes, high)) {
            *limb += add;
        }
        // h × r, les mots au-delà de 2¹³⁰ revenant multipliés par 5.
        let mut wide = [0u64; 5];
        for (i, &h) in self.h.iter().enumerate() {
            for (j, &r) in self.r.iter().enumerate() {
                let folded = if i + j >= 5 { 5 * u64::from(r) } else { u64::from(r) };
                wide[(i + j) % 5] += u64::from(h) * folded;
            }
        }
        let mut carry = 0u64;
        for (limb, value) in self.h.iter_mut().zip(wide) {
            let sum = value + carry;
            *limb = sum as u32 & LIMB;
            carry = sum >> 26;
        }
        let sum = u64::from(self.h[0]) + carry * 5;
        self.h[0] = sum as u32 & LIMB;
        self.h[1] += (sum >> 26) as u32;
    }

    /// Morceau complété par des zéros jusqu'à 16 octets (assemblage de la RFC 8439 §2.8).
    fn update_padded(&mut self, data: &[u8]) {
        for chunk in data.chunks(16) {
            let mut bytes = [0u8; 16];
            bytes[..chunk.len()].copy_from_slice(chunk);
            self.block(&bytes, 1);
        }
    }

    fn finish(mut self) -> [u8; TAG] {
        for _ in 0..2 {
            let mut carry = 0;
            for limb in &mut self.h {
                let sum = *limb + carry;
                *limb = sum & LIMB;
                carry = sum >> 26;
            }
            self.h[0] += carry * 5;
        }
        // h − (2¹³⁰ − 5) = h + 5 − 2¹³⁰ : retenu quand la retenue sort du dernier mot.
        let mut reduced = [0u32; 5];
        let mut carry = 5;
        for (slot, limb) in reduced.iter_mut().zip(self.h) {
            let sum = limb + carry;
            *slot = sum & LIMB;
            carry = sum >> 26;
        }
        let mask = 0u32.wrapping_sub(carry & 1);
        let mut value = 0u128;
        for (index, (limb, less)) in self.h.into_iter().zip(reduced).enumerate() {
            let kept = (limb & !mask) | (less & mask);
            // Les bits au-delà de 2¹²⁸ tombent.
            value = value.wrapping_add(u128::from(kept) << (26 * index));
        }
        value.wrapping_add(u128::from_le_bytes(self.pad)).to_le_bytes()
    }
}

fn authenticate(key: &Key, nonce: &Nonce, associated: &[u8], data: &[u8]) -> [u8; TAG] {
    let mut one_time = [0u8; 32];
    one_time.copy_from_slice(&block(key, nonce, 0)[..32]);
    let mut mac = Poly1305::new(&one_time);
    mac.update_padded(associated);
    mac.update_padded(data);
    let mut lengths = [0u8; 16];
    lengths[..8].copy_from_slice(&(associated.len() as u64).to_le_bytes());
    lengths[8..].copy_from_slice(&(data.len() as u64).to_le_bytes());
    mac.block(&lengths, 1);
    mac.finish()
}

#[cfg(test)]
#[path = "chacha20_poly1305_tests.rs"]
mod tests;
