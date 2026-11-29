//! Allocation de bits paramétrique (A/52 § 6.2.2) : densité spectrale, intégration par
//! bandes, excitation, courbe de masquage, allocation delta, puis pointeurs `bap` (ou `hebap`
//! de l'AHT, annexe E § E.2.4.3). Arithmétique entière, identique au codeur.

use super::ac3_tables::{
    BAND_START, DB_PER_BIT, FAST_DECAY, FLOOR, HEARING_THRESHOLD, LOG_ADD, MASK_TAB, SLOW_DECAY,
    SLOW_GAIN,
};

/// Paramètres communs d'un bloc (baie) et fréquence d'échantillonnage.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AllocationParams {
    pub slow_decay: i32,
    pub fast_decay: i32,
    pub slow_gain: i32,
    pub db_per_bit: i32,
    pub floor: i32,
    /// Indice du seuil d'audition et décalage des bandes aux fréquences divisées.
    pub rate_code: u8,
    pub rate_shift: u8,
}

impl AllocationParams {
    /// Codes du bloc ; aux fréquences divisées, les décroissances sont divisées d'autant.
    pub(super) fn set_codes(&mut self, sdcycod: u32, fdcycod: u32, sgaincod: u32, dbpbcod: u32, floorcod: u32) {
        self.slow_decay = SLOW_DECAY[sdcycod as usize & 3] >> self.rate_shift;
        self.fast_decay = FAST_DECAY[fdcycod as usize & 3] >> self.rate_shift;
        self.slow_gain = SLOW_GAIN[sgaincod as usize & 3];
        self.db_per_bit = DB_PER_BIT[dbpbcod as usize & 3];
        self.floor = FLOOR[floorcod as usize & 7];
    }
}

/// Allocation delta d'un canal (§ 6.2.2.6) : segments de bandes décalés de ±6 dB.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct DeltaAllocation {
    pub active: bool,
    pub segments: usize,
    pub offsets: [u8; 8],
    pub lengths: [u8; 8],
    pub values: [u8; 8],
}

/// Paramètres propres à un canal.
#[derive(Debug, Clone, Copy)]
pub(super) struct ChannelAllocation<'a> {
    pub start: usize,
    pub end: usize,
    pub snr_offset: i32,
    pub fast_gain: i32,
    /// Fuites initiales du canal de couplage (cplfleak, cplsleak).
    pub leak: Option<(i32, i32)>,
    pub lfe: bool,
    pub delta: &'a DeltaAllocation,
}

/// Tampons de travail réutilisés d'un appel à l'autre.
pub(super) struct BitAllocator {
    psd: [i32; 256],
    band_psd: [i32; 50],
    mask: [i32; 50],
}

#[inline]
fn log_add(a: i32, b: i32) -> i32 {
    let difference = a - b;
    let address = ((difference.abs() >> 1) as usize).min(255);
    if difference >= 0 {
        a + i32::from(LOG_ADD[address])
    } else {
        b + i32::from(LOG_ADD[address])
    }
}

/// Compensation basse fréquence (calc_lowcomp, § 6.2.2.4).
#[inline]
fn low_compensation(value: i32, b0: i32, b1: i32, band: usize) -> i32 {
    if band < 7 {
        if b0 + 256 == b1 {
            384
        } else if b0 > b1 {
            (value - 64).max(0)
        } else {
            value
        }
    } else if band < 20 {
        if b0 + 256 == b1 {
            320
        } else if b0 > b1 {
            (value - 64).max(0)
        } else {
            value
        }
    } else {
        (value - 128).max(0)
    }
}

impl BitAllocator {
    pub(super) fn new() -> Self {
        Self {
            psd: [0; 256],
            band_psd: [0; 50],
            mask: [0; 50],
        }
    }

    /// Calcule `bap[start..end]` à partir des exposants ; `table` : `BAP_TAB` ou `HEBAP_TAB`.
    /// Renvoie `false` si l'allocation delta sort des 50 bandes (flux invalide).
    pub(super) fn allocate(
        &mut self,
        exponents: &[u8; 256],
        params: &AllocationParams,
        channel: &ChannelAllocation<'_>,
        table: &[u8; 64],
        bap: &mut [u8; 256],
    ) -> bool {
        let (start, end) = (channel.start, channel.end.min(253));
        if start >= end {
            return true;
        }
        // Décalage SNR nul (csnroffst = fsnroffst = 0) : aucune mantisse transmise.
        if channel.snr_offset == -960 {
            bap[start..end].fill(0);
            return true;
        }
        // Densité spectrale et intégration par bandes.
        for bin in start..end {
            self.psd[bin] = 3072 - (i32::from(exponents[bin]) << 7);
        }
        let band_start = usize::from(MASK_TAB[start]);
        let band_end = usize::from(MASK_TAB[end - 1]) + 1;
        let mut bin = start;
        for band in band_start..band_end {
            let last = usize::from(BAND_START[band + 1]).min(end);
            let mut sum = self.psd[bin];
            for &value in &self.psd[bin + 1..last] {
                sum = log_add(sum, value);
            }
            self.band_psd[band] = sum;
            bin = last;
        }

        // Excitation.
        let band_psd = &self.band_psd;
        let fast_gain = channel.fast_gain;
        let mut excite = [0i32; 50];
        let (mut fast_leak, mut slow_leak);
        let begin;
        if band_start == 0 {
            let lfe_last = |band: usize| channel.lfe && band == 6;
            let mut low = low_compensation(0, band_psd[0], band_psd[1], 0);
            excite[0] = band_psd[0] - fast_gain - low;
            low = low_compensation(low, band_psd[1], band_psd[2], 1);
            excite[1] = band_psd[1] - fast_gain - low;
            let mut first = 7;
            fast_leak = 0;
            slow_leak = 0;
            for band in 2..7.min(band_end) {
                if !lfe_last(band) {
                    low = low_compensation(low, band_psd[band], band_psd[band + 1], band);
                }
                fast_leak = band_psd[band] - fast_gain;
                slow_leak = band_psd[band] - params.slow_gain;
                excite[band] = fast_leak - low;
                if !lfe_last(band) && band_psd[band] <= band_psd[band + 1] {
                    first = band + 1;
                    break;
                }
            }
            for band in first..band_end.min(22) {
                if !lfe_last(band) {
                    low = low_compensation(low, band_psd[band], band_psd[band + 1], band);
                }
                fast_leak = (fast_leak - params.fast_decay).max(band_psd[band] - fast_gain);
                slow_leak = (slow_leak - params.slow_decay).max(band_psd[band] - params.slow_gain);
                excite[band] = (fast_leak - low).max(slow_leak);
            }
            begin = 22;
        } else {
            begin = band_start;
            let (fast, slow) = channel.leak.unwrap_or((0, 0));
            fast_leak = (fast << 8) + 768;
            slow_leak = (slow << 8) + 768;
        }
        for band in begin..band_end {
            fast_leak = (fast_leak - params.fast_decay).max(band_psd[band] - fast_gain);
            slow_leak = (slow_leak - params.slow_decay).max(band_psd[band] - params.slow_gain);
            excite[band] = fast_leak.max(slow_leak);
        }

        // Courbe de masquage.
        let threshold = &HEARING_THRESHOLD[usize::from(params.rate_code.min(2))];
        for band in band_start..band_end {
            let mut value = excite[band];
            if band_psd[band] < params.db_per_bit {
                value += (params.db_per_bit - band_psd[band]) >> 2;
            }
            let hearing = i32::from(threshold[(band >> params.rate_shift).min(49)]);
            self.mask[band] = value.max(hearing);
        }

        // Allocation delta.
        let delta = channel.delta;
        if delta.active {
            let mut band = band_start;
            for segment in 0..delta.segments.min(8) {
                band += usize::from(delta.offsets[segment]);
                let length = usize::from(delta.lengths[segment]);
                if band >= 50 || length > 50 - band {
                    return false;
                }
                let value = i32::from(delta.values[segment]);
                let shift = if value >= 4 { (value - 3) << 7 } else { (value - 4) << 7 };
                for mask in &mut self.mask[band..band + length] {
                    *mask += shift;
                }
                band += length;
            }
        }

        // Pointeurs d'allocation.
        let mut bin = start;
        for band in band_start..band_end {
            let mask = (((self.mask[band] - channel.snr_offset - params.floor).max(0)) & 0x1FE0)
                + params.floor;
            let last = usize::from(BAND_START[band + 1]).min(end);
            for index in bin..last {
                let address = ((self.psd[index] - mask) >> 5).clamp(0, 63) as usize;
                bap[index] = table[address];
            }
            bin = last;
        }
        true
    }
}

#[cfg(test)]
#[path = "ac3_bit_allocation_tests.rs"]
mod tests;
