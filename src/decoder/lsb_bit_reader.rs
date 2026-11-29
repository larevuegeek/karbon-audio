//! Lecture de bits LSB-first (WavPack, TTA) : le premier bit lu est le bit de poids faible
//! du premier octet. Un cache de 64 bits limite les accès à la tranche. Une lecture au-delà
//! de la fin rend des zéros et lève un indicateur consulté en fin de bloc : la boucle des
//! échantillons ne teste ainsi aucune erreur.

pub(crate) struct LsbBitReader<'a> {
    data: &'a [u8],
    /// Prochain octet de `data` à charger.
    next: usize,
    /// Bits non lus, le prochain en bit 0 ; les bits au-delà de `available` valent 0.
    cache: u64,
    available: u32,
    overrun: bool,
}

impl<'a> LsbBitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, next: 0, cache: 0, available: 0, overrun: false }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.get(self.next..self.next + 8) {
            let word = u64::from_le_bytes(bytes.try_into().unwrap());
            let count = (64 - self.available) / 8;
            self.cache |= word << self.available;
            self.available += count * 8;
            self.next += count as usize;
            if self.available < 64 {
                self.cache &= (1u64 << self.available) - 1;
            }
        } else {
            while self.available <= 56 && self.next < self.data.len() {
                self.cache |= u64::from(self.data[self.next]) << self.available;
                self.available += 8;
                self.next += 1;
            }
        }
    }

    /// La lecture a dépassé la fin des données.
    pub(crate) fn overrun(&self) -> bool {
        self.overrun
    }

    /// Bits non lus jusqu'à la fin des données (0 après un dépassement).
    pub(crate) fn remaining_bits(&self) -> usize {
        (self.data.len() - self.next) * 8 + self.available as usize
    }

    #[inline(always)]
    pub(crate) fn read_bit(&mut self) -> bool {
        if self.available == 0 {
            self.refill();
            if self.available == 0 {
                self.overrun = true;
                return false;
            }
        }
        let bit = self.cache & 1 != 0;
        self.cache >>= 1;
        self.available -= 1;
        bit
    }

    /// Lit `count` bits (0 à 32), le premier lu en bit de poids faible.
    #[inline(always)]
    pub(crate) fn read_bits(&mut self, count: u32) -> u32 {
        debug_assert!(count <= 32);
        if self.available < count {
            self.refill();
            if self.available < count {
                self.overrun = true;
                let value = self.cache as u32;
                self.cache = 0;
                self.available = 0;
                return value;
            }
        }
        let value = (self.cache & ((1u64 << count) - 1)) as u32;
        self.cache >>= count;
        self.available -= count;
        value
    }

    /// Compte les bits à 1 consécutifs et consomme le 0 qui les termine ; s'arrête sans le
    /// consommer après `limit` bits à 1.
    #[inline(always)]
    pub(crate) fn read_ones(&mut self, limit: u32) -> u32 {
        let mut count = 0;
        loop {
            if self.available == 0 {
                self.refill();
                if self.available == 0 {
                    self.overrun = true;
                    return count;
                }
            }
            let ones = (!self.cache).trailing_zeros().min(self.available);
            if count + ones >= limit {
                let take = limit - count;
                self.cache = self.cache.checked_shr(take).unwrap_or(0);
                self.available -= take;
                return limit;
            }
            if ones < self.available {
                self.cache = (self.cache >> ones) >> 1;
                self.available -= ones + 1;
                return count + ones;
            }
            count += ones;
            self.cache = 0;
            self.available = 0;
        }
    }

    /// Code tronqué dans 0..=`max` : `n − 1` bits, puis un bit de plus pour les valeurs hautes.
    #[inline(always)]
    pub(crate) fn read_code(&mut self, max: u32) -> u32 {
        if max < 2 {
            return if max == 1 { self.read_bits(1) } else { 0 };
        }
        let bits = 32 - max.leading_zeros();
        let extras = ((1u64 << bits) - u64::from(max) - 1) as u32;
        let code = self.read_bits(bits - 1);
        if code >= extras { (code << 1).wrapping_sub(extras).wrapping_add(self.read_bits(1)) } else { code }
    }
}
