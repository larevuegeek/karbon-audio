//! Lecture du flux de bits Speex, poids fort en tête, avec les règles de libspeex : une lecture
//! au-delà de la fin marque le débordement, définitif, et rend 0.

pub(super) struct SpeexBits<'a> {
    bytes: &'a [u8],
    position: usize,
    total: usize,
    overflow: bool,
}

impl<'a> SpeexBits<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0, total: bytes.len() * 8, overflow: false }
    }

    pub(super) fn unpack(&mut self, count: u32) -> u32 {
        if self.position + count as usize > self.total {
            self.overflow = true;
        }
        if self.overflow {
            return 0;
        }
        let mut value = 0;
        for _ in 0..count {
            let byte = self.bytes[self.position >> 3];
            value = value << 1 | u32::from(byte >> (7 - (self.position & 7)) & 1);
            self.position += 1;
        }
        value
    }

    /// Bit suivant, sans avancer.
    pub(super) fn peek(&mut self) -> u32 {
        if self.position + 1 > self.total {
            self.overflow = true;
        }
        if self.overflow {
            return 0;
        }
        u32::from(self.bytes[self.position >> 3] >> (7 - (self.position & 7)) & 1)
    }

    pub(super) fn advance(&mut self, count: usize) {
        if self.overflow || self.position + count > self.total {
            self.overflow = true;
            return;
        }
        self.position += count;
    }

    /// Bits restants, −1 après un débordement.
    pub(super) fn remaining(&self) -> i64 {
        if self.overflow { -1 } else { (self.total - self.position) as i64 }
    }
}
