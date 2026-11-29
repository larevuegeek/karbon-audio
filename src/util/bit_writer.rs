//! Écriture de bits MSB-first dans un tampon d'octets (FLAC).
//! Un accumulateur de 64 bits évite d'écrire octet par octet.

pub(crate) struct BitWriter {
    bytes: Vec<u8>,
    /// Bits en attente, alignés à droite.
    accumulator: u64,
    pending: u32,
}

impl BitWriter {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            accumulator: 0,
            pending: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
        self.accumulator = 0;
        self.pending = 0;
    }

    /// Écrit les `count` bits de poids faible de `value` (0 à 32 bits).
    #[inline(always)]
    pub(crate) fn write(&mut self, value: u32, count: u32) {
        debug_assert!(count <= 32);
        if count == 0 {
            return;
        }
        let masked = u64::from(value) & ((1u64 << count) - 1);
        self.accumulator = (self.accumulator << count) | masked;
        self.pending += count;
        if self.pending >= 32 {
            self.pending -= 32;
            let word = (self.accumulator >> self.pending) as u32;
            self.bytes.extend_from_slice(&word.to_be_bytes());
        }
    }

    pub(crate) fn write_u64(&mut self, value: u64, count: u32) {
        if count > 32 {
            self.write((value >> 32) as u32, count - 32);
            self.write(value as u32, 32);
        } else {
            self.write(value as u32, count);
        }
    }

    #[inline(always)]
    pub(crate) fn write_signed(&mut self, value: i32, count: u32) {
        self.write(value as u32, count);
    }

    /// `zeros` bits à 0 suivis d'un 1 (codage unaire).
    #[inline(always)]
    pub(crate) fn write_unary(&mut self, mut zeros: u32) {
        while zeros >= 32 {
            self.write(0, 32);
            zeros -= 32;
        }
        self.write(1, zeros + 1);
    }

    /// Code Rice d'une valeur repliée : quotient unaire puis `parameter` bits de reste,
    /// écrits en une fois quand ils tiennent dans 32 bits.
    #[inline(always)]
    pub(crate) fn write_rice(&mut self, folded: u32, parameter: u32) {
        let quotient = folded >> parameter;
        let length = quotient + 1 + parameter;
        if length <= 32 {
            let remainder = folded & ((1u32 << parameter) - 1);
            self.write((1u32 << parameter) | remainder, length);
        } else {
            self.write_unary(quotient);
            self.write(folded, parameter);
        }
    }

    /// Complète l'octet en cours avec des zéros et vide l'accumulateur.
    pub(crate) fn align_and_flush(&mut self) {
        let padding = (8 - self.pending % 8) % 8;
        self.write(0, padding);
        while self.pending >= 8 {
            self.pending -= 8;
            self.bytes.push((self.accumulator >> self.pending) as u8);
        }
        self.accumulator = 0;
    }

    /// Octets complets écrits ; appeler `align_and_flush` avant.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut Vec<u8> {
        &mut self.bytes
    }

    pub(crate) fn bit_len(&self) -> usize {
        self.bytes.len() * 8 + self.pending as usize
    }
}

impl BitWriter {
    /// Ajoute tous les bits d'un autre écrivain (corps de sous-trame préparé à part).
    pub(crate) fn append(&mut self, other: &BitWriter) {
        let mut words = other.bytes.chunks_exact(4);
        for word in &mut words {
            self.write(u32::from_be_bytes(word.try_into().unwrap()), 32);
        }
        for &byte in words.remainder() {
            self.write(u32::from(byte), 8);
        }
        let pending = other.pending;
        if pending > 0 {
            self.write((other.accumulator & ((1u64 << pending) - 1)) as u32, pending);
        }
    }
}
