//! Lecture de bits, poids fort en premier. Au-delà de la fin, des zéros sont rendus :
//! l'appelant teste `overrun` une fois par bloc plutôt qu'à chaque lecture.

#[derive(Clone)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// Les bits suivants, calés à gauche ; au moins 57 sont valides.
    #[inline(always)]
    pub fn window(&self) -> u64 {
        let start = self.position >> 3;
        let word = match self.data.get(start..start + 8) {
            Some(bytes) => u64::from_be_bytes(bytes.try_into().unwrap_or_default()),
            None => self.last_window(start),
        };
        word << (self.position & 7)
    }

    #[cold]
    fn last_window(&self, start: usize) -> u64 {
        let mut bytes = [0; 8];
        let tail = self.data.get(start..).unwrap_or_default();
        bytes[..tail.len()].copy_from_slice(tail);
        u64::from_be_bytes(bytes)
    }

    #[inline(always)]
    pub fn skip(&mut self, count: u32) {
        self.position += count as usize;
    }

    /// Jusqu'à 32 bits, non signés.
    #[inline(always)]
    pub fn read(&mut self, count: u32) -> u32 {
        let value = top_bits(self.window(), count);
        self.skip(count);
        value
    }

    /// Jusqu'à 32 bits, en complément à deux.
    pub fn read_signed(&mut self, count: u32) -> i32 {
        if count == 0 {
            return 0;
        }
        let shift = 32 - count;
        ((self.read(count) << shift) as i32) >> shift
    }

    #[inline(always)]
    pub fn read_bit(&mut self) -> bool {
        self.read(1) != 0
    }

    pub fn position(&self) -> usize {
        self.position
    }

    pub fn align(&mut self, bits: usize) {
        self.position = self.position.next_multiple_of(bits);
    }

    pub fn remaining(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.position)
    }

    pub fn overrun(&self) -> bool {
        self.position > self.data.len() * 8
    }
}

/// Les `count` bits de tête (0 à 32) d'une fenêtre.
#[inline(always)]
pub(crate) fn top_bits(window: u64, count: u32) -> u32 {
    (window >> 1 >> (63 - count)) as u32
}
