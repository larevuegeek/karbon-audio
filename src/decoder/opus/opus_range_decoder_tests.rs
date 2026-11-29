use super::*;

/// Codeur d'intervalle de référence (RFC 6716, section 5.1), pour les allers-retours.
struct Encoder {
    buffer: Vec<u8>,
    offset: usize,
    end_offset: usize,
    end_window: u32,
    end_bits: u32,
    range: u32,
    value: u32,
    remainder: i32,
    extension: u32,
}

impl Encoder {
    fn new(size: usize) -> Self {
        Self {
            buffer: vec![0; size],
            offset: 0,
            end_offset: 0,
            end_window: 0,
            end_bits: 0,
            range: CODE_TOP,
            value: 0,
            remainder: -1,
            extension: 0,
        }
    }

    fn write(&mut self, byte: u32) {
        self.buffer[self.offset] = byte as u8;
        self.offset += 1;
    }

    fn carry_out(&mut self, symbol: u32) {
        if symbol != SYM_MAX {
            let carry = symbol >> SYM_BITS;
            if self.remainder >= 0 {
                self.write(self.remainder as u32 + carry);
            }
            while self.extension > 0 {
                self.write((SYM_MAX + carry) & SYM_MAX);
                self.extension -= 1;
            }
            self.remainder = (symbol & SYM_MAX) as i32;
        } else {
            self.extension += 1;
        }
    }

    fn normalize(&mut self) {
        while self.range <= CODE_BOT {
            self.carry_out(self.value >> (CODE_BITS - SYM_BITS - 1));
            self.value = (self.value << SYM_BITS) & (CODE_TOP - 1);
            self.range <<= SYM_BITS;
        }
    }

    fn encode(&mut self, low: u32, high: u32, total: u32) {
        let r = self.range / total;
        if low > 0 {
            self.value = self.value.wrapping_add(self.range - r * (total - low));
            self.range = r * (high - low);
        } else {
            self.range -= r * (total - high);
        }
        self.normalize();
    }

    fn bit_logp(&mut self, bit: bool, logp: u32) {
        let s = self.range >> logp;
        let r = self.range - s;
        if bit {
            self.value = self.value.wrapping_add(r);
        }
        self.range = if bit { s } else { r };
        self.normalize();
    }

    fn icdf(&mut self, symbol: usize, icdf: &[u8], bits: u32) {
        let r = self.range >> bits;
        if symbol > 0 {
            self.value = self.value.wrapping_add(self.range - r * u32::from(icdf[symbol - 1]));
            self.range = r * u32::from(icdf[symbol - 1] - icdf[symbol]);
        } else {
            self.range -= r * u32::from(icdf[symbol]);
        }
        self.normalize();
    }

    fn bits(&mut self, value: u32, bits: u32) {
        if self.end_bits + bits > 32 {
            while self.end_bits >= 8 {
                self.end_offset += 1;
                let index = self.buffer.len() - self.end_offset;
                self.buffer[index] = self.end_window as u8;
                self.end_window >>= 8;
                self.end_bits -= 8;
            }
        }
        self.end_window |= value << self.end_bits;
        self.end_bits += bits;
    }

    fn uint(&mut self, value: u32, total: u32) {
        let top = total - 1;
        let bits = ilog(top);
        if bits > UINT_BITS {
            let shift = bits - UINT_BITS;
            let head_total = (top >> shift) + 1;
            let head = value >> shift;
            self.encode(head, head + 1, head_total);
            self.bits(value & ((1 << shift) - 1), shift);
        } else {
            self.encode(value, value + 1, total);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        let mut l = CODE_BITS as i32 - ilog(self.range) as i32;
        let mut mask = (CODE_TOP - 1) >> l;
        let mut end = (self.value.wrapping_add(mask)) & !mask;
        if (end | mask) >= self.value.wrapping_add(self.range) {
            l += 1;
            mask >>= 1;
            end = (self.value.wrapping_add(mask)) & !mask;
        }
        while l > 0 {
            self.carry_out(end >> (CODE_BITS - SYM_BITS - 1));
            end = (end << SYM_BITS) & (CODE_TOP - 1);
            l -= SYM_BITS as i32;
        }
        if self.remainder >= 0 || self.extension > 0 {
            self.carry_out(0);
        }
        while self.end_bits >= 8 {
            self.end_offset += 1;
            let index = self.buffer.len() - self.end_offset;
            self.buffer[index] = self.end_window as u8;
            self.end_window >>= 8;
            self.end_bits -= 8;
        }
        if self.end_bits > 0 {
            let index = self.buffer.len() - self.end_offset - 1;
            self.buffer[index] |= self.end_window as u8;
        }
        self.buffer
    }
}

enum Symbol {
    Frequency(u32, u32, u32),
    Bit(bool, u32),
    Icdf(usize),
    Raw(u32, u32),
    Uint(u32, u32),
}

const ICDF: [u8; 5] = [200, 150, 90, 30, 0];

fn symbols(seed: u32, count: usize) -> Vec<Symbol> {
    let mut seed = seed;
    let mut next = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        seed >> 8
    };
    (0..count)
        .map(|_| match next() % 5 {
            0 => {
                let total = 2 + next() % 1000;
                let low = next() % total;
                let high = low + 1 + next() % (total - low);
                Symbol::Frequency(low, high, total)
            }
            1 => Symbol::Bit(next() % 3 == 0, 1 + next() % 15),
            2 => Symbol::Icdf(next() as usize % ICDF.len()),
            3 => {
                let bits = 1 + next() % 24;
                Symbol::Raw(next() & ((1 << bits) - 1), bits)
            }
            _ => {
                let total = 2 + next() % 100_000;
                Symbol::Uint(next() % total, total)
            }
        })
        .collect()
}

#[test]
fn decodes_what_the_reference_encoder_wrote() {
    for seed in 0..40 {
        let symbols = symbols(seed, 300);
        let mut encoder = Encoder::new(4000);
        for symbol in &symbols {
            match *symbol {
                Symbol::Frequency(low, high, total) => encoder.encode(low, high, total),
                Symbol::Bit(bit, logp) => encoder.bit_logp(bit, logp),
                Symbol::Icdf(value) => encoder.icdf(value, &ICDF, 8),
                Symbol::Raw(value, bits) => encoder.bits(value, bits),
                Symbol::Uint(value, total) => encoder.uint(value, total),
            }
        }
        let bytes = encoder.finish();
        let mut decoder = OpusRangeDecoder::new(&bytes);
        for symbol in &symbols {
            match *symbol {
                Symbol::Frequency(low, high, total) => {
                    let value = decoder.decode(total);
                    assert!((low..high).contains(&value));
                    decoder.update(low, high, total);
                }
                Symbol::Bit(bit, logp) => assert_eq!(decoder.decode_bit_logp(logp), bit),
                Symbol::Icdf(value) => assert_eq!(decoder.decode_icdf(&ICDF, 8), value),
                Symbol::Raw(value, bits) => assert_eq!(decoder.decode_bits(bits), value),
                Symbol::Uint(value, total) => assert_eq!(decoder.decode_uint(total), value),
            }
        }
        assert!(!decoder.has_error());
        assert!(decoder.tell() as usize <= bytes.len() * 8);
    }
}

#[test]
fn tell_starts_at_one_bit_and_counts_eighths() {
    let decoder = OpusRangeDecoder::new(&[0x55; 16]);
    assert_eq!(decoder.tell(), 1);
    assert_eq!(decoder.tell_frac(), 8);
    let mut decoder = OpusRangeDecoder::new(&[0x55; 16]);
    decoder.decode_bits(13);
    assert_eq!(decoder.tell(), 14);
}

#[test]
fn reading_past_the_end_yields_zeros_without_panicking() {
    for data in [&[][..], &[0xFF][..], &[1, 2, 3][..]] {
        let mut decoder = OpusRangeDecoder::new(data);
        for round in 0..200u32 {
            let _ = decoder.decode_icdf(&ICDF, 8);
            let _ = decoder.decode_bit_logp(1 + round % 15);
            let _ = decoder.decode_uint(2 + round * 1000);
            let _ = decoder.decode_bits(round % 25);
        }
        decoder.shrink(10);
        assert_eq!(decoder.storage(), 0);
    }
}
