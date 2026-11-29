//! Lecture de bits MSB-first d'une trame AC-3, sans résultat par lecture : au-delà de la
//! trame, les bits lus valent 0 et le dépassement est signalé par `overrun`, contrôlé par
//! l'appelant à la fin de chaque bloc. Chaque lecture charge 8 octets d'un coup.

pub(super) struct Ac3BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Ac3BitReader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// Vrai si la lecture a dépassé la fin des données.
    pub(super) fn overrun(&self) -> bool {
        self.position > self.data.len() * 8
    }

    /// Mot de 64 bits commençant à l'octet `byte`, complété par des zéros en fin de données.
    #[cold]
    fn tail_word(&self, byte: usize) -> u64 {
        tail_word(self.data, byte)
    }
}

#[cold]
fn tail_word(data: &[u8], byte: usize) -> u64 {
    let mut bytes = [0u8; 8];
    if let Some(rest) = data.get(byte..) {
        let count = rest.len().min(8);
        bytes[..count].copy_from_slice(&rest[..count]);
    }
    u64::from_be_bytes(bytes)
}

impl Ac3BitReader<'_> {
    /// Lit `count` bits (0 à 32) comme entier non signé.
    #[inline(always)]
    pub(super) fn bits(&mut self, count: u32) -> u32 {
        let start = self.position;
        let byte = start >> 3;
        let word = match self.data.get(byte..).and_then(|rest| rest.first_chunk::<8>()) {
            Some(bytes) => u64::from_be_bytes(*bytes),
            None => self.tail_word(byte),
        };
        self.position = start.saturating_add(count as usize);
        // Deux décalages : un décalage de 64 bits n'est pas permis (count = 0).
        (((word << (start & 7)) >> 1) >> (63 - count)) as u32
    }

    #[inline(always)]
    pub(super) fn bit(&mut self) -> bool {
        self.bits(1) != 0
    }

    /// Lit `count` bits (1 à 32) en complément à deux.
    #[inline(always)]
    pub(super) fn signed(&mut self, count: u32) -> i32 {
        let value = self.bits(count);
        ((value << (32 - count)) as i32) >> (32 - count)
    }

    pub(super) fn skip(&mut self, count: usize) {
        self.position = self.position.saturating_add(count);
    }
}

#[cfg(test)]
#[path = "ac3_bit_reader_tests.rs"]
mod tests;
