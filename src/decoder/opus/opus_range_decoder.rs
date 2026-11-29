//! Décodeur entropique d'intervalle d'Opus (RFC 6716, section 4.1) : symboles lus depuis le
//! début du paquet, bits bruts lus depuis la fin. Une lecture au-delà des données rend des
//! zéros, comme la référence : un paquet tronqué se décode sans erreur ni panique.

const SYM_BITS: u32 = 8;
const CODE_BITS: u32 = 32;
const SYM_MAX: u32 = (1 << SYM_BITS) - 1;
const CODE_TOP: u32 = 1 << (CODE_BITS - 1);
const CODE_BOT: u32 = CODE_TOP >> SYM_BITS;
const CODE_EXTRA: u32 = (CODE_BITS - 2) % SYM_BITS + 1;
const UINT_BITS: u32 = 8;
const WINDOW_SIZE: u32 = 32;
/// Résolution fractionnaire de `tell_frac` (huitièmes de bit).
pub(crate) const BITRES: u32 = 3;

/// Nombre de bits significatifs (`EC_ILOG`) : 0 pour 0.
#[inline(always)]
pub(crate) fn ilog(value: u32) -> u32 {
    32 - value.leading_zeros()
}

pub(crate) struct OpusRangeDecoder<'a> {
    data: &'a [u8],
    /// Octets utilisables (réduit par la redondance CELT en fin de trame).
    storage: usize,
    offset: usize,
    end_offset: usize,
    end_window: u32,
    end_bits: u32,
    total_bits: i32,
    range: u32,
    value: u32,
    remainder: u32,
    ext: u32,
    /// Entier hors bornes lu par `decode_uint` (flux invalide ; sans effet sur le décodage).
    #[cfg_attr(not(test), allow(dead_code))]
    error: bool,
}

impl<'a> OpusRangeDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self {
            data,
            storage: data.len(),
            offset: 0,
            end_offset: 0,
            end_window: 0,
            end_bits: 0,
            total_bits: (CODE_BITS + 1 - ((CODE_BITS - CODE_EXTRA) / SYM_BITS) * SYM_BITS) as i32,
            range: 1 << CODE_EXTRA,
            value: 0,
            remainder: 0,
            ext: 0,
            error: false,
        };
        decoder.remainder = decoder.read_byte();
        decoder.value = decoder.range - 1 - (decoder.remainder >> (SYM_BITS - CODE_EXTRA));
        decoder.normalize();
        decoder
    }

    #[inline(always)]
    fn read_byte(&mut self) -> u32 {
        if self.offset < self.storage {
            let byte = self.data[self.offset];
            self.offset += 1;
            u32::from(byte)
        } else {
            0
        }
    }

    #[inline(always)]
    fn read_byte_from_end(&mut self) -> u32 {
        if self.end_offset < self.storage {
            self.end_offset += 1;
            u32::from(self.data[self.storage - self.end_offset])
        } else {
            0
        }
    }

    #[inline(always)]
    fn normalize(&mut self) {
        while self.range <= CODE_BOT {
            self.total_bits += SYM_BITS as i32;
            self.range <<= SYM_BITS;
            let previous = self.remainder;
            self.remainder = self.read_byte();
            let symbol = ((previous << SYM_BITS) | self.remainder) >> (SYM_BITS - CODE_EXTRA);
            self.value = (self.value.wrapping_shl(SYM_BITS).wrapping_add(SYM_MAX & !symbol)) & (CODE_TOP - 1);
        }
    }

    /// Fréquence cumulée du prochain symbole sur un total `total` (> 0).
    #[inline(always)]
    pub(crate) fn decode(&mut self, total: u32) -> u32 {
        self.ext = self.range / total;
        let symbol = self.value / self.ext.max(1);
        total - (symbol + 1).min(total)
    }

    /// Comme `decode` pour un total de `1 << bits`.
    #[inline(always)]
    pub(crate) fn decode_bin(&mut self, bits: u32) -> u32 {
        self.ext = self.range >> bits;
        let symbol = self.value / self.ext.max(1);
        (1 << bits) - (symbol + 1).min(1 << bits)
    }

    #[inline(always)]
    pub(crate) fn update(&mut self, low: u32, high: u32, total: u32) {
        let scaled = self.ext.wrapping_mul(total.wrapping_sub(high));
        self.value = self.value.wrapping_sub(scaled);
        self.range =
            if low > 0 { self.ext.wrapping_mul(high.wrapping_sub(low)) } else { self.range.wrapping_sub(scaled) };
        self.normalize();
    }

    /// Bit de probabilité `1 / 2^logp` d'être à 1.
    #[inline(always)]
    pub(crate) fn decode_bit_logp(&mut self, logp: u32) -> bool {
        let range = self.range;
        let value = self.value;
        let scaled = range >> logp;
        let bit = value < scaled;
        if !bit {
            self.value = value - scaled;
        }
        self.range = if bit { scaled } else { range - scaled };
        self.normalize();
        bit
    }

    /// Symbole selon une table de fréquences cumulées inverses sur `1 << bits`.
    /// La table se termine par 0 (tables normatives) ; sinon le dernier symbole est rendu.
    #[inline(always)]
    pub(crate) fn decode_icdf(&mut self, icdf: &[u8], bits: u32) -> usize {
        let mut scaled = self.range;
        let value = self.value;
        let ratio = scaled >> bits;
        let mut symbol = 0;
        let mut previous;
        loop {
            previous = scaled;
            scaled = ratio.wrapping_mul(u32::from(icdf[symbol]));
            if value >= scaled || symbol + 1 >= icdf.len() {
                break;
            }
            symbol += 1;
        }
        self.value = value.wrapping_sub(scaled);
        self.range = previous.wrapping_sub(scaled);
        self.normalize();
        symbol
    }

    /// Entier uniforme dans `0..total` (`total` > 1).
    pub(crate) fn decode_uint(&mut self, total: u32) -> u32 {
        let top = total.saturating_sub(1);
        let mut bits = ilog(top);
        if bits > UINT_BITS {
            bits -= UINT_BITS;
            let head_total = (top >> bits) + 1;
            let head = self.decode(head_total);
            self.update(head, head + 1, head_total);
            let value = (head << bits) | self.decode_bits(bits);
            if value <= top {
                return value;
            }
            self.error = true;
            top
        } else {
            let total = total.max(1);
            let value = self.decode(total);
            self.update(value, value + 1, total);
            value
        }
    }

    /// `bits` (≤ 25) bits bruts lus depuis la fin du paquet.
    #[inline(always)]
    pub(crate) fn decode_bits(&mut self, bits: u32) -> u32 {
        let mut window = self.end_window;
        let mut available = self.end_bits;
        if available < bits {
            loop {
                window |= self.read_byte_from_end() << available;
                available += SYM_BITS;
                if available > WINDOW_SIZE - SYM_BITS {
                    break;
                }
            }
        }
        let value = if bits == 0 { 0 } else { window & (u32::MAX >> (32 - bits)) };
        self.end_window = window.checked_shr(bits).unwrap_or(0);
        self.end_bits = available - bits;
        self.total_bits += bits as i32;
        value
    }

    /// Bits consommés, arrondis à l'entier supérieur.
    #[inline(always)]
    pub(crate) fn tell(&self) -> i32 {
        self.total_bits - ilog(self.range) as i32
    }

    /// Bits consommés en huitièmes de bit.
    pub(crate) fn tell_frac(&self) -> u32 {
        let total = (self.total_bits as u32) << BITRES;
        let mut log = ilog(self.range);
        let mut range = self.range >> (log - 16);
        for _ in 0..BITRES {
            range = (range * range) >> 15;
            let bit = range >> 16;
            log = (log << 1) | bit;
            range >>= bit;
        }
        total.wrapping_sub(log)
    }

    /// Considère les bits lus jusqu'à `bits` (trame CELT de silence).
    pub(crate) fn skip_to(&mut self, bits: i32) {
        self.total_bits += bits - self.tell();
    }

    /// Taille utile des données en octets.
    pub(crate) fn storage(&self) -> usize {
        self.storage
    }

    /// Réduit les données utiles (redondance placée en fin de trame).
    pub(crate) fn shrink(&mut self, bytes: usize) {
        self.storage = self.storage.saturating_sub(bytes);
    }

    /// Intervalle final : contrôle de conformité (`OPUS_GET_FINAL_RANGE`).
    pub(crate) fn range(&self) -> u32 {
        self.range
    }

    #[cfg(test)]
    pub(crate) fn has_error(&self) -> bool {
        self.error
    }
}

#[cfg(test)]
#[path = "opus_range_decoder_tests.rs"]
mod tests;
