//! Chiffrement d'AirPlay 1 : chaque paquet audio en AES-128-CBC (IV repris à chaque
//! paquet), la clé AES envoyée chiffrée en RSA-OAEP (SHA-1) avec la clé publique des
//! AirPort Express, connue de tous les émetteurs.

use crate::util::base64::base64_decode;
use crate::util::system_random::fill_random;
use std::io;
use std::sync::OnceLock;

/// Module RSA 2048 bits des AirPort Express (exposant 65537).
const AIRPORT_MODULUS: &str = "59dE8qLieItsH1WgjrcFRKj6eUWqi+bGLOX1HL3U3GhC/j0Qg90u3sG/1CUtwC5vOYvfDmFI6oSFXi5ELabWJmT2dKHzBJKa3k9ok+8t9ucRqMd6DZHJ2YCCLlDRKSKv6kDqnw4UwPdpOMXziC/AMj3Z/lUVX1G7WSHCAWKf1zNS1eLvqr+boEjXuBOitnZ/bDzPHrTOZz0Dew0uowxf/+sG+NCK3eQJVxqcaJ/vEHKIVd2M+5qL71yJQ+87X6oV3eaYvt3zWZYD6z5vYTcrtij2VZ9Zmni/UAaHqn9JdsBWLUEpVviYnhimNVvYFZeCXg/IdTQ+x4IRdiXNv5hEew==";
const RSA_EXPONENT: [u8; 3] = [1, 0, 1];

/// Clé et IV d'une session.
pub(crate) struct Cipher {
    round_keys: [[u8; 16]; 11],
    pub(crate) raw_key: [u8; 16],
    pub(crate) iv: [u8; 16],
}

impl Cipher {
    pub(crate) fn random() -> io::Result<Self> {
        let (mut key, mut iv) = ([0u8; 16], [0u8; 16]);
        fill_random(&mut key)?;
        fill_random(&mut iv)?;
        Ok(Self::new(key, iv))
    }

    pub(crate) fn new(raw_key: [u8; 16], iv: [u8; 16]) -> Self {
        Self { round_keys: expand_key(&raw_key), raw_key, iv }
    }

    /// Chiffre les blocs entiers de `payload` ; le reste (moins de 16 octets) part en
    /// clair, comme l'attend le récepteur.
    pub(crate) fn encrypt(&self, payload: &mut [u8]) {
        let mut previous = self.iv;
        for block in payload.as_chunks_mut::<16>().0 {
            for (byte, chain) in block.iter_mut().zip(previous) {
                *byte ^= chain;
            }
            encrypt_block(&self.round_keys, block);
            previous = *block;
        }
    }

    /// Clé AES chiffrée pour l'appareil (champ `rsaaeskey` de l'annonce).
    pub(crate) fn wrapped_key(&self) -> io::Result<Vec<u8>> {
        let modulus = base64_decode(AIRPORT_MODULUS).ok_or_else(|| io::Error::other("clé AirPort illisible"))?;
        let mut seed = [0u8; 20];
        fill_random(&mut seed)?;
        rsa_oaep_encrypt(&modulus, &self.raw_key, &seed)
    }
}

// ----- AES-128 -----

/// Table de substitution d'AES, calculée (inverse dans GF(2⁸) puis transformation affine).
fn sbox() -> &'static [u8; 256] {
    static SBOX: OnceLock<[u8; 256]> = OnceLock::new();
    SBOX.get_or_init(|| {
        let mut table = [0u8; 256];
        let (mut p, mut q) = (1u8, 1u8);
        loop {
            // p parcourt le groupe multiplicatif (générateur 3), q son inverse.
            p ^= (p << 1) ^ if p & 0x80 != 0 { 0x1B } else { 0 };
            q ^= q << 1;
            q ^= q << 2;
            q ^= q << 4;
            if q & 0x80 != 0 {
                q ^= 0x09;
            }
            table[usize::from(p)] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
            if p == 1 {
                break;
            }
        }
        table[0] = 0x63;
        table
    })
}

fn expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let sbox = sbox();
    let mut words = [[0u8; 4]; 44];
    for (index, word) in words.iter_mut().take(4).enumerate() {
        word.copy_from_slice(&key[index * 4..index * 4 + 4]);
    }
    let mut rcon = 1u8;
    for index in 4..44 {
        let mut word = words[index - 1];
        if index % 4 == 0 {
            word.rotate_left(1);
            for byte in &mut word {
                *byte = sbox[usize::from(*byte)];
            }
            word[0] ^= rcon;
            rcon = xtime(rcon);
        }
        for (byte, earlier) in word.iter_mut().zip(words[index - 4]) {
            *byte ^= earlier;
        }
        words[index] = word;
    }
    let mut round_keys = [[0u8; 16]; 11];
    for (round, round_key) in round_keys.iter_mut().enumerate() {
        for column in 0..4 {
            round_key[column * 4..column * 4 + 4].copy_from_slice(&words[round * 4 + column]);
        }
    }
    round_keys
}

fn xtime(byte: u8) -> u8 {
    (byte << 1) ^ if byte & 0x80 != 0 { 0x1B } else { 0 }
}

fn encrypt_block(round_keys: &[[u8; 16]; 11], state: &mut [u8; 16]) {
    let sbox = sbox();
    let add = |state: &mut [u8; 16], key: &[u8; 16]| state.iter_mut().zip(key).for_each(|(byte, key)| *byte ^= key);
    add(state, &round_keys[0]);
    for (round, key) in round_keys.iter().enumerate().skip(1) {
        for byte in state.iter_mut() {
            *byte = sbox[usize::from(*byte)];
        }
        // Décalage des lignes (état rangé par colonnes).
        let shifted = *state;
        for column in 0..4 {
            for row in 0..4 {
                state[column * 4 + row] = shifted[((column + row) % 4) * 4 + row];
            }
        }
        if round < 10 {
            for column in state.as_chunks_mut::<4>().0 {
                let [a, b, c, d] = [column[0], column[1], column[2], column[3]];
                let all = a ^ b ^ c ^ d;
                column[0] ^= all ^ xtime(a ^ b);
                column[1] ^= all ^ xtime(b ^ c);
                column[2] ^= all ^ xtime(c ^ d);
                column[3] ^= all ^ xtime(d ^ a);
            }
        }
        add(state, key);
    }
}

// ----- SHA-1 -----

pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (slot, word) in w.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (index, &word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, temp);
        }
        for (value, add) in h.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut out = [0u8; 20];
    for (bytes, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        bytes.copy_from_slice(&value.to_be_bytes());
    }
    out
}

/// MGF1 (SHA-1) : masque de `len` octets.
fn mgf1(seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 20);
    let mut counter = 0u32;
    while out.len() < len {
        let mut input = seed.to_vec();
        input.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&sha1(&input));
        counter += 1;
    }
    out.truncate(len);
    out
}

// ----- RSA-OAEP -----

/// Chiffre `message` en RSA-OAEP (SHA-1, MGF1, sans étiquette) ; `seed` : 20 octets aléatoires.
pub(crate) fn rsa_oaep_encrypt(modulus: &[u8], message: &[u8], seed: &[u8; 20]) -> io::Result<Vec<u8>> {
    let modulus = strip_zeros(modulus);
    let k = modulus.len();
    if k < 2 * 20 + 2 || message.len() > k - 2 * 20 - 2 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "message trop long pour la clé RSA"));
    }
    let mut db = sha1(&[]).to_vec();
    db.resize(k - 20 - 1 - message.len() - 1, 0);
    db.push(1);
    db.extend_from_slice(message);
    for (byte, mask) in db.iter_mut().zip(mgf1(seed, k - 20 - 1)) {
        *byte ^= mask;
    }
    let mut masked_seed = *seed;
    for (byte, mask) in masked_seed.iter_mut().zip(mgf1(&db, 20)) {
        *byte ^= mask;
    }
    let mut encoded = vec![0u8];
    encoded.extend_from_slice(&masked_seed);
    encoded.extend_from_slice(&db);
    Ok(mod_pow(&encoded, &RSA_EXPONENT, modulus))
}

fn strip_zeros(bytes: &[u8]) -> &[u8] {
    &bytes[bytes.iter().position(|&byte| byte != 0).unwrap_or(bytes.len())..]
}

/// `base^exponent mod modulus` (grand-boutiste, modulus impair), rendu sur la taille du module.
pub(crate) fn mod_pow(base: &[u8], exponent: &[u8], modulus: &[u8]) -> Vec<u8> {
    let modulus_bytes = strip_zeros(modulus);
    let n = limbs(modulus_bytes, None);
    let size = n.len();
    let montgomery = Montgomery::new(n);
    let base = montgomery.reduce_input(&limbs(base, None));
    let mut result = montgomery.one();
    let base = montgomery.enter_form(&base);
    for byte in strip_zeros(exponent) {
        for bit in (0..8).rev() {
            result = montgomery.multiply(&result, &result);
            if byte >> bit & 1 == 1 {
                result = montgomery.multiply(&result, &base);
            }
        }
    }
    let plain = montgomery.leave_form(&result);
    let mut out = vec![0u8; modulus_bytes.len()];
    for (index, limb) in plain.iter().enumerate().take(size) {
        for (shift, byte) in limb.to_le_bytes().into_iter().enumerate() {
            let position = index * 4 + shift;
            if position < out.len() {
                let at = out.len() - 1 - position;
                out[at] = byte;
            }
        }
    }
    out
}

/// Grand-boutiste vers mots de 32 bits petit-boutistes ; `size` : longueur imposée.
fn limbs(bytes: &[u8], size: Option<usize>) -> Vec<u32> {
    let bytes = strip_zeros(bytes);
    let count = size.unwrap_or(bytes.len().div_ceil(4).max(1));
    let mut out = vec![0u32; count.max(bytes.len().div_ceil(4))];
    for (position, &byte) in bytes.iter().rev().enumerate() {
        out[position / 4] |= u32::from(byte) << (8 * (position % 4));
    }
    out
}

/// Arithmétique de Montgomery modulo `n` (impair), R = 2^(32·taille).
struct Montgomery {
    n: Vec<u32>,
    /// -n⁻¹ mod 2³².
    inverse: u32,
    /// R² mod n.
    r2: Vec<u32>,
}

impl Montgomery {
    fn new(n: Vec<u32>) -> Self {
        let mut inverse = 1u32;
        for _ in 0..5 {
            inverse = inverse.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(inverse)));
        }
        let size = n.len();
        // R² mod n par doublements successifs.
        let mut r2 = vec![0u32; size];
        r2[0] = 1;
        for _ in 0..64 * size {
            let carry = shift_left(&mut r2);
            if carry || !less_than(&r2, &n) {
                subtract(&mut r2, &n);
            }
        }
        Self { n, inverse: inverse.wrapping_neg(), r2 }
    }

    fn one(&self) -> Vec<u32> {
        let mut one = vec![0u32; self.n.len()];
        one[0] = 1;
        self.enter_form(&one)
    }

    /// Ramène une entrée sous le module (au besoin) à la bonne taille.
    fn reduce_input(&self, value: &[u32]) -> Vec<u32> {
        let size = self.n.len();
        let mut reduced = vec![0u32; size];
        // Horner sur les mots : valeur = Σ mot·2^(32i), chaque étape réduite.
        for &limb in value.iter().rev() {
            for _ in 0..32 {
                let carry = shift_left(&mut reduced);
                if carry || !less_than(&reduced, &self.n) {
                    subtract(&mut reduced, &self.n);
                }
            }
            let mut add = vec![0u32; size];
            add[0] = limb;
            let carry = add_into(&mut reduced, &add);
            if carry || !less_than(&reduced, &self.n) {
                subtract(&mut reduced, &self.n);
            }
        }
        reduced
    }

    fn enter_form(&self, value: &[u32]) -> Vec<u32> {
        self.multiply(value, &self.r2)
    }

    fn leave_form(&self, value: &[u32]) -> Vec<u32> {
        let mut one = vec![0u32; self.n.len()];
        one[0] = 1;
        self.multiply(value, &one)
    }

    /// a·b·R⁻¹ mod n (CIOS).
    fn multiply(&self, a: &[u32], b: &[u32]) -> Vec<u32> {
        let size = self.n.len();
        let mut t = vec![0u32; size + 2];
        for &a_limb in a.iter().take(size) {
            let mut carry = 0u64;
            for j in 0..size {
                let sum = u64::from(t[j]) + u64::from(a_limb) * u64::from(b[j]) + carry;
                t[j] = sum as u32;
                carry = sum >> 32;
            }
            let sum = u64::from(t[size]) + carry;
            t[size] = sum as u32;
            t[size + 1] = (sum >> 32) as u32;
            let m = t[0].wrapping_mul(self.inverse);
            let mut carry = (u64::from(t[0]) + u64::from(m) * u64::from(self.n[0])) >> 32;
            for j in 1..size {
                let sum = u64::from(t[j]) + u64::from(m) * u64::from(self.n[j]) + carry;
                t[j - 1] = sum as u32;
                carry = sum >> 32;
            }
            let sum = u64::from(t[size]) + carry;
            t[size - 1] = sum as u32;
            t[size] = t[size + 1] + (sum >> 32) as u32;
            t[size + 1] = 0;
        }
        let mut result = t[..size].to_vec();
        if t[size] != 0 || !less_than(&result, &self.n) {
            subtract(&mut result, &self.n);
        }
        result
    }
}

fn shift_left(value: &mut [u32]) -> bool {
    let mut carry = 0u32;
    for limb in value.iter_mut() {
        let next = *limb >> 31;
        *limb = (*limb << 1) | carry;
        carry = next;
    }
    carry != 0
}

fn add_into(value: &mut [u32], other: &[u32]) -> bool {
    let mut carry = 0u64;
    for (limb, &add) in value.iter_mut().zip(other) {
        let sum = u64::from(*limb) + u64::from(add) + carry;
        *limb = sum as u32;
        carry = sum >> 32;
    }
    carry != 0
}

fn subtract(value: &mut [u32], other: &[u32]) {
    let mut borrow = 0i64;
    for (limb, &sub) in value.iter_mut().zip(other) {
        let difference = i64::from(*limb) - i64::from(sub) - borrow;
        *limb = difference as u32;
        borrow = i64::from(difference < 0);
    }
}

fn less_than(a: &[u32], b: &[u32]) -> bool {
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x != y {
            return x < y;
        }
    }
    false
}

#[cfg(test)]
#[path = "airplay_crypto_tests.rs"]
mod tests;
