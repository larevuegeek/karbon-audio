//! Lecture de bits Vorbis : poids faible d'abord (Vorbis I, section 2.1.4), cache de 64 bits.
//! Au-delà de la fin du paquet, toute lecture échoue (« fin de paquet » de la spécification).

use std::io;

fn end_of_packet() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "Fin de paquet Vorbis")
}

pub(crate) struct VorbisBitReader<'a> {
    data: &'a [u8],
    /// Prochain octet à charger dans le cache.
    position: usize,
    /// Bits à venir, le prochain dans le bit de poids faible. Au-delà de `bits`, le cache
    /// contient soit les bits suivants du paquet, soit des zéros.
    cache: u64,
    bits: u32,
}

impl<'a> VorbisBitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            cache: 0,
            bits: 0,
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.get(self.position..self.position + 8) {
            // Recharge sans branche : les octets partiellement chargés reviendront identiques.
            let word = u64::from_le_bytes(bytes.try_into().unwrap());
            self.cache |= word << self.bits;
            let added = (63 - self.bits) >> 3;
            self.position += added as usize;
            self.bits += added << 3;
        } else {
            while self.bits <= 56 && self.position < self.data.len() {
                self.cache |= u64::from(self.data[self.position]) << self.bits;
                self.position += 1;
                self.bits += 8;
            }
        }
    }

    /// Bits restant à lire.
    pub(crate) fn remaining(&self) -> u64 {
        u64::from(self.bits) + 8 * (self.data.len() - self.position) as u64
    }

    /// Les `count` (≤ 32) prochains bits, complétés par des zéros en fin de paquet.
    #[inline(always)]
    pub(crate) fn peek(&mut self, count: u32) -> u32 {
        if self.bits < count {
            self.refill();
        }
        (self.cache & ((1u64 << count) - 1)) as u32
    }

    #[inline(always)]
    pub(crate) fn consume(&mut self, count: u32) -> io::Result<()> {
        if self.bits < count {
            self.refill();
            if self.bits < count {
                self.exhaust();
                return Err(end_of_packet());
            }
        }
        self.cache >>= count;
        self.bits -= count;
        Ok(())
    }

    fn exhaust(&mut self) {
        self.position = self.data.len();
        self.cache = 0;
        self.bits = 0;
    }

    /// Lit `count` bits (0 à 32).
    #[inline(always)]
    pub(crate) fn read(&mut self, count: u32) -> io::Result<u32> {
        debug_assert!(count <= 32);
        if self.bits < count {
            self.refill();
            if self.bits < count {
                self.exhaust();
                return Err(end_of_packet());
            }
        }
        let value = (self.cache & ((1u64 << count) - 1)) as u32;
        self.cache >>= count;
        self.bits -= count;
        Ok(value)
    }

    #[inline(always)]
    pub(crate) fn read_bool(&mut self) -> io::Result<bool> {
        Ok(self.read(1)? != 0)
    }
}

#[cfg(test)]
#[path = "vorbis_bit_reader_tests.rs"]
mod tests;
