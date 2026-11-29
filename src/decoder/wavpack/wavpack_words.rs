//! Décodage entropique WavPack : chaque résidu est situé par un nombre de bits à 1 parmi
//! des intervalles adaptatifs (trois médianes par canal), puis précisé par un code tronqué
//! (sans perte) ou par dichotomie jusqu'à la tolérance d'erreur (hybride). Les longues
//! suites de zéros sont codées d'un bloc quand les médianes sont au plus bas.

use crate::decoder::lsb_bit_reader::LsbBitReader;
use super::wavpack_math::{exp2_le16, exp2s, log2};
use crate::decoder::invalid_data;
use crate::source::format::wavpack::{BlockHeader, FALSE_STEREO, HYBRID_BALANCE, HYBRID_BITRATE, HYBRID_FLAG, MONO_FLAG};
use std::io;

/// Au-delà de 16 bits à 1, le compte est codé à part (échappement).
const LIMIT_ONES: u32 = 16;

#[derive(Debug, Clone, Copy, Default)]
struct Channel {
    median: [u32; 3],
    slow_level: i32,
    bitrate_acc: u32,
    bitrate_delta: u32,
    error_limit: u32,
}

impl Channel {
    #[inline(always)]
    fn get_med(&self, index: usize) -> u32 {
        (self.median[index] >> 4) + 1
    }

    #[inline(always)]
    fn inc_med(&mut self, index: usize) {
        let divisor = 128 >> index;
        self.median[index] = self.median[index].wrapping_add((self.median[index].wrapping_add(divisor) / divisor).wrapping_mul(5));
    }

    #[inline(always)]
    fn dec_med(&mut self, index: usize) {
        let divisor = 128 >> index;
        self.median[index] = self.median[index].wrapping_sub((self.median[index].wrapping_add(divisor - 2) / divisor).wrapping_mul(2));
    }
}

/// Niveau lissé : décroissance de 1/256 par échantillon.
#[inline(always)]
fn level_decay(level: i32) -> i32 {
    level.wrapping_add(0x80) >> 8
}

#[derive(Debug, Default)]
pub(crate) struct WordsDecoder {
    channels: [Channel; 2],
    holding_one: bool,
    holding_zero: bool,
    zeros: u32,
    hybrid: bool,
    hybrid_bitrate: bool,
    hybrid_balance: bool,
    mono: bool,
}

impl WordsDecoder {
    /// État initial d'un bloc (rien ne passe d'un bloc à l'autre).
    pub(crate) fn reset(&mut self, header: &BlockHeader) {
        *self = Self {
            hybrid: header.flags & HYBRID_FLAG != 0,
            hybrid_bitrate: header.flags & HYBRID_BITRATE != 0,
            hybrid_balance: header.flags & HYBRID_BALANCE != 0,
            mono: header.flags & (MONO_FLAG | FALSE_STEREO) != 0,
            ..Self::default()
        };
    }

    /// `ID_ENTROPY_VARS` : trois médianes par canal codé.
    pub(crate) fn read_entropy_vars(&mut self, content: &[u8]) -> io::Result<()> {
        let channels = if self.mono { 1 } else { 2 };
        if content.len() < 6 * channels {
            return Err(invalid_data("Médianes WavPack incomplètes"));
        }
        for (channel, values) in self.channels[..channels].iter_mut().zip(content.as_chunks::<6>().0) {
            for (median, bytes) in channel.median.iter_mut().zip(values.as_chunks::<2>().0) {
                *median = exp2_le16(bytes) as u32;
            }
        }
        Ok(())
    }

    /// `ID_HYBRID_PROFILE` : niveaux lissés (débit variable), débit cible et sa variation.
    pub(crate) fn read_hybrid_profile(&mut self, content: &[u8]) -> io::Result<()> {
        let channels = if self.mono { 1 } else { 2 };
        let mut words = content.as_chunks::<2>().0.iter();
        let mut next = || words.next().ok_or_else(|| invalid_data("Profil hybride WavPack incomplet"));
        if self.hybrid_bitrate {
            for channel in &mut self.channels[..channels] {
                channel.slow_level = exp2_le16(next()?);
            }
        }
        for channel in &mut self.channels[..channels] {
            let bytes = next()?;
            channel.bitrate_acc = u32::from(u16::from_le_bytes([bytes[0], bytes[1]])) << 16;
        }
        for channel in &mut self.channels[..channels] {
            channel.bitrate_delta = match next() {
                Ok(bytes) => exp2_le16(bytes) as u32,
                Err(_) => 0,
            };
        }
        Ok(())
    }

    /// Tolérance d'erreur de chaque canal pour l'échantillon qui commence.
    fn update_error_limit(&mut self) {
        let channels = if self.mono { 1 } else { 2 };
        let mut bitrate = [0i32; 2];
        let mut slow = [0i32; 2];
        for (index, channel) in self.channels[..channels].iter_mut().enumerate() {
            channel.bitrate_acc = channel.bitrate_acc.wrapping_add(channel.bitrate_delta);
            bitrate[index] = (channel.bitrate_acc >> 16) as i32;
            slow[index] = level_decay(channel.slow_level);
        }
        if !self.mono && self.hybrid_bitrate && self.hybrid_balance {
            let balance = (slow[1] - slow[0] + bitrate[1] + 1) >> 1;
            if balance > bitrate[0] {
                bitrate[1] = bitrate[0] * 2;
                bitrate[0] = 0;
            } else if -balance > bitrate[0] {
                bitrate[0] *= 2;
                bitrate[1] = 0;
            } else {
                bitrate[1] = bitrate[0] + balance;
                bitrate[0] -= balance;
            }
        }
        for (index, channel) in self.channels[..channels].iter_mut().enumerate() {
            channel.error_limit = if !self.hybrid_bitrate {
                exp2s(bitrate[index]) as u32
            } else if slow[index] - bitrate[index] > -0x100 {
                exp2s(slow[index] - bitrate[index] + 0x100) as u32
            } else {
                0
            };
        }
    }

    /// Compte de l'échappement : longueur unaire puis bits de la valeur (bit fort implicite).
    #[inline]
    fn read_escape(reader: &mut LsbBitReader) -> Option<u32> {
        let bits = reader.read_ones(33);
        if bits == 33 {
            return None;
        }
        Some(if bits < 2 { bits } else { reader.read_bits(bits - 1) | 1 << (bits - 1) })
    }

    /// Décode `output.len()` résidus ; en stéréo, entrelacés gauche puis droite.
    pub(crate) fn decode(&mut self, reader: &mut LsbBitReader, output: &mut [i32]) -> io::Result<()> {
        let invalid = || invalid_data("Résidus WavPack incohérents");
        if self.mono {
            for sample in output.iter_mut() {
                *sample = self.decode_one::<0>(reader).ok_or_else(invalid)?;
            }
        } else {
            for frame in output.as_chunks_mut::<2>().0 {
                frame[0] = self.decode_one::<0>(reader).ok_or_else(invalid)?;
                frame[1] = self.decode_one::<1>(reader).ok_or_else(invalid)?;
            }
        }
        if reader.overrun() {
            return Err(invalid_data("Flux de bits WavPack trop court"));
        }
        Ok(())
    }

    #[inline(always)]
    fn decode_one<const CHANNEL: usize>(&mut self, reader: &mut LsbBitReader) -> Option<i32> {
        if self.channels[0].median[0] < 2 && self.channels[1].median[0] < 2 && !self.holding_zero && !self.holding_one {
            if self.zeros > 0 {
                self.zeros -= 1;
                if self.zeros > 0 {
                    let level = &mut self.channels[CHANNEL].slow_level;
                    *level = level.wrapping_sub(level_decay(*level));
                    return Some(0);
                }
            } else {
                self.zeros = Self::read_escape(reader)?;
                if self.zeros > 0 {
                    for state in &mut self.channels {
                        state.median = [0; 3];
                    }
                    let level = &mut self.channels[CHANNEL].slow_level;
                    *level = level.wrapping_sub(level_decay(*level));
                    return Some(0);
                }
            }
        }

        let ones = if self.holding_zero {
            self.holding_zero = false;
            0
        } else {
            let mut ones = reader.read_ones(LIMIT_ONES + 1);
            if ones > LIMIT_ONES {
                return None;
            }
            if ones == LIMIT_ONES {
                ones = Self::read_escape(reader)?.wrapping_add(LIMIT_ONES);
            }
            let count = if self.holding_one { (ones >> 1) + 1 } else { ones >> 1 };
            self.holding_one = ones & 1 != 0;
            self.holding_zero = !self.holding_one;
            count
        };

        if self.hybrid && CHANNEL == 0 {
            self.update_error_limit();
        }

        let state = &mut self.channels[CHANNEL];
        let (mut low, mut high);
        if ones == 0 {
            low = 0;
            high = state.get_med(0) - 1;
            state.dec_med(0);
        } else {
            low = state.get_med(0);
            state.inc_med(0);
            if ones == 1 {
                high = low.wrapping_add(state.get_med(1)).wrapping_sub(1);
                state.dec_med(1);
            } else {
                low = low.wrapping_add(state.get_med(1));
                state.inc_med(1);
                if ones == 2 {
                    high = low.wrapping_add(state.get_med(2)).wrapping_sub(1);
                    state.dec_med(2);
                } else {
                    low = low.wrapping_add((ones - 2).wrapping_mul(state.get_med(2)));
                    high = low.wrapping_add(state.get_med(2)).wrapping_sub(1);
                    state.inc_med(2);
                }
            }
        }
        low &= 0x7FFF_FFFF;
        high &= 0x7FFF_FFFF;
        if low > high {
            high = low;
        }
        let mut mid = (high + low + 1) >> 1;
        if state.error_limit == 0 {
            mid = reader.read_code(high - low).wrapping_add(low);
        } else {
            while high - low > state.error_limit {
                if reader.read_bit() {
                    low = mid;
                } else {
                    high = mid - 1;
                }
                mid = (high + low + 1) >> 1;
            }
        }
        let value = if reader.read_bit() { !(mid as i32) } else { mid as i32 };
        if self.hybrid_bitrate {
            state.slow_level = state.slow_level.wrapping_sub(level_decay(state.slow_level)).wrapping_add(log2(mid));
        }
        Some(value)
    }
}
