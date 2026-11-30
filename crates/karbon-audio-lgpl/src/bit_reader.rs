//! Lecture de bits MSB-first (FLAC, MPEG Audio, AAC, ALAC) sur une tranche en mémoire.
//! Un cache de 64 bits aligné à gauche limite les accès à la tranche : la plupart des
//! lectures se résument à un décalage. Vorbis lit LSB-first et possède son propre lecteur.
//! (Copie de `src/decoder/bit_reader.rs` de karbon-audio, MIT OR Apache-2.0 : ce crate ne dépend pas
//! de karbon-audio. Seules les fonctions utiles au WMA servent.)

#![allow(dead_code)]

use std::io;

#[derive(Clone)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// Prochain octet de `data` à charger dans le cache.
    next: usize,
    /// Bits non lus, alignés sur le bit de poids fort ; les bits au-delà de `available` valent 0.
    cache: u64,
    available: u32,
}

fn end_of_data() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "Fin des données binaires")
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            next: 0,
            cache: 0,
            available: 0,
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.get(self.next..self.next + 8) {
            // Chemin rapide : huit octets lus d'un coup, seuls les octets entiers sont gardés.
            let word = u64::from_be_bytes(bytes.try_into().unwrap());
            let count = (64 - self.available) / 8;
            self.cache |= word >> self.available;
            self.available += count * 8;
            self.next += count as usize;
            if self.available < 64 {
                self.cache &= !(u64::MAX >> self.available);
            }
        } else {
            while self.available <= 56 && self.next < self.data.len() {
                self.cache |= u64::from(self.data[self.next]) << (56 - self.available);
                self.available += 8;
                self.next += 1;
            }
        }
    }

    /// Bits déjà consommés depuis le début de la tranche.
    #[inline]
    pub(crate) fn position(&self) -> usize {
        self.next * 8 - self.available as usize
    }

    #[inline]
    pub(crate) fn remaining_bits(&self) -> usize {
        self.data.len() * 8 - self.position()
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_byte_aligned(&self) -> bool {
        self.available % 8 == 0
    }

    pub(crate) fn align_to_byte(&mut self) {
        let skip = self.available % 8;
        self.cache <<= skip;
        self.available -= skip;
    }

    /// Lit `count` bits (0 à 32) comme entier non signé.
    #[inline(always)]
    pub(crate) fn read_bits(&mut self, count: u32) -> io::Result<u32> {
        debug_assert!(count <= 32);
        if count == 0 {
            return Ok(0);
        }
        if self.available < count {
            self.refill();
            if self.available < count {
                return Err(end_of_data());
            }
        }
        let value = (self.cache >> (64 - count)) as u32;
        self.cache <<= count;
        self.available -= count;
        Ok(value)
    }

    /// Lit `count` bits (0 à 32) en complément à deux.
    #[inline(always)]
    pub(crate) fn read_signed(&mut self, count: u32) -> io::Result<i32> {
        if count == 0 {
            return Ok(0);
        }
        let value = self.read_bits(count)?;
        Ok(((value << (32 - count)) as i32) >> (32 - count))
    }

    /// Lit jusqu'à 64 bits.
    pub(crate) fn read_bits_u64(&mut self, count: u32) -> io::Result<u64> {
        debug_assert!(count <= 64);
        if count <= 32 {
            return Ok(u64::from(self.read_bits(count)?));
        }
        let high = u64::from(self.read_bits(count - 32)?);
        let low = u64::from(self.read_bits(32)?);
        Ok((high << 32) | low)
    }

    #[inline(always)]
    pub(crate) fn read_bit(&mut self) -> io::Result<bool> {
        Ok(self.read_bits(1)? != 0)
    }

    /// Consulte jusqu'à 32 bits sans les consommer ; complète par des zéros en fin de tranche.
    #[inline(always)]
    pub(crate) fn peek_bits(&mut self, count: u32) -> u32 {
        debug_assert!(count > 0 && count <= 32);
        if self.available < count {
            self.refill();
        }
        (self.cache >> (64 - count)) as u32
    }

    /// Consomme des bits déjà consultés ; `count` ne doit pas dépasser les bits disponibles.
    #[inline(always)]
    pub(crate) fn consume(&mut self, count: u32) -> io::Result<()> {
        if count > self.available {
            self.refill();
            if count > self.available {
                return Err(end_of_data());
            }
        }
        self.cache = if count == 64 { 0 } else { self.cache << count };
        self.available -= count;
        Ok(())
    }

    pub(crate) fn skip_bits(&mut self, mut count: usize) -> io::Result<()> {
        while count > 32 {
            self.read_bits(32)?;
            count -= 32;
        }
        self.read_bits(count as u32)?;
        Ok(())
    }

    /// Compte les bits à 0 avant le prochain bit à 1, et consomme ce 1 (codage unaire).
    #[inline(always)]
    pub(crate) fn read_unary(&mut self) -> io::Result<u32> {
        let mut zeros = 0;
        loop {
            // Les bits au-delà de `available` valent 0 : un 1 trouvé est forcément valide.
            if self.cache != 0 {
                let leading = self.cache.leading_zeros();
                // `leading` vaut au plus 63 : le décalage de 64 doit être évité.
                self.cache = self.cache.checked_shl(leading + 1).unwrap_or(0);
                self.available -= leading + 1;
                return Ok(zeros + leading);
            }
            zeros += self.available;
            self.available = 0;
            self.refill();
            if self.available == 0 {
                return Err(end_of_data());
            }
        }
    }

    /// Décode une suite de codes Rice signés (zigzag) de paramètre `parameter` (0 à 30) :
    /// quotient unaire, puis `parameter` bits de reste. Boucle critique de FLAC.
    /// Le cas courant (code entier dans le cache) ne fait qu'un `leading_zeros` et deux décalages.
    pub(crate) fn read_rice_signed(
        &mut self,
        parameter: u32,
        output: &mut [i32],
    ) -> io::Result<()> {
        debug_assert!(parameter <= 30);
        let mut cache = self.cache;
        let mut available = self.available;
        for sample in output.iter_mut() {
            if available < 32 {
                self.cache = cache;
                self.available = available;
                self.refill();
                cache = self.cache;
                available = self.available;
            }
            let zeros = cache.leading_zeros();
            let consumed = zeros + 1 + parameter;
            let folded = if consumed <= available {
                // Les `parameter + 1` bits à partir du 1 de fin d'unaire : 1 suivi du reste.
                let top = ((cache << zeros) >> (63 - parameter)) as u32;
                cache = cache.checked_shl(consumed).unwrap_or(0);
                available -= consumed;
                (zeros.wrapping_shl(parameter)) | (top ^ (1 << parameter))
            } else {
                // Unaire plus long que le cache ou fin de tranche : chemin général.
                self.cache = cache;
                self.available = available;
                let quotient = self.read_unary()?;
                let remainder = self.read_bits(parameter)?;
                cache = self.cache;
                available = self.available;
                quotient.wrapping_shl(parameter) | remainder
            };
            *sample = ((folded >> 1) as i32) ^ -((folded & 1) as i32);
        }
        self.cache = cache;
        self.available = available;
        Ok(())
    }

    /// Octets restants à partir de la position, si elle est alignée sur un octet.
    #[cfg(test)]
    pub(crate) fn remaining_bytes(&self) -> Option<&'a [u8]> {
        if !self.is_byte_aligned() {
            return None;
        }
        self.data.get(self.position() / 8..)
    }
}

