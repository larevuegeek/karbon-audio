//! Mise en forme temporelle du bruit (TNS, ISO/IEC 14496-3, 4.6.9) : lecture des filtres et
//! filtrage tout-pôles des coefficients spectraux, par fenêtre.

use super::aac_ics::IcsInfo;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::f64::consts::FRAC_PI_2;
use std::io;

pub(crate) const TNS_MAX_ORDER: usize = 20;

#[derive(Debug, Clone, Copy, Default)]
struct TnsFilter {
    /// Étendue en bandes, depuis le haut du spectre.
    length: u8,
    order: u8,
    /// Filtrage vers les fréquences basses.
    downward: bool,
    lpc: [f32; TNS_MAX_ORDER],
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Tns {
    pub present: bool,
    filter_count: [u8; 8],
    filters: [[TnsFilter; 3]; 8],
}

impl Tns {
    /// tns_data() ; `max_order` : 12 en LC, 20 en Main pour les fenêtres longues, 7 en courtes.
    pub(crate) fn read(
        &mut self,
        reader: &mut BitReader<'_>,
        info: &IcsInfo,
        max_order: usize,
    ) -> io::Result<()> {
        let short = info.is_short();
        let (count_bits, length_bits, order_bits) = if short { (1, 4, 3) } else { (2, 6, 5) };
        let max_order = if short { 7 } else { max_order };
        self.present = true;
        for window in 0..info.num_windows {
            let count = reader.read_bits(count_bits)? as usize;
            self.filter_count[window] = count as u8;
            if count == 0 {
                continue;
            }
            let resolution = 3 + reader.read_bits(1)?;
            for filter in &mut self.filters[window][..count] {
                filter.length = reader.read_bits(length_bits)? as u8;
                let order = reader.read_bits(order_bits)? as usize;
                if order > max_order {
                    return Err(invalid_data("Ordre de filtre TNS excessif"));
                }
                filter.order = order as u8;
                if order == 0 {
                    continue;
                }
                filter.downward = reader.read_bit()?;
                let compress = reader.read_bits(1)?;
                let bits = resolution - compress;
                // Quantification inverse en arc sinus (4.6.9.3), puis passage aux coefficients
                // du prédicteur par récurrence de Levinson.
                let half = f64::from(1u32 << (resolution - 1));
                let positive = (half - 0.5) / FRAC_PI_2;
                let negative = (half + 0.5) / FRAC_PI_2;
                let mut lpc = [0.0f64; TNS_MAX_ORDER];
                let mut previous = [0.0f64; TNS_MAX_ORDER];
                for m in 0..order {
                    let raw = reader.read_signed(bits)?;
                    let value = f64::from(raw);
                    let reflection = (value / if raw >= 0 { positive } else { negative }).sin();
                    previous[..m].copy_from_slice(&lpc[..m]);
                    for i in 0..m {
                        lpc[i] = previous[i] + reflection * previous[m - 1 - i];
                    }
                    lpc[m] = reflection;
                }
                for (target, &value) in filter.lpc.iter_mut().zip(&lpc[..order]) {
                    *target = value as f32;
                }
            }
        }
        Ok(())
    }

    /// Filtre les coefficients d'un canal (après stéréo M/S et intensité).
    pub(crate) fn apply(
        &self,
        info: &IcsInfo,
        bands: &[u16],
        tns_max_bands: usize,
        window_length: usize,
        coefficients: &mut [f32],
    ) {
        let num_bands = bands.len() - 1;
        let limit = tns_max_bands.min(info.max_sfb);
        for window in 0..info.num_windows {
            let spectrum = &mut coefficients[window * window_length..(window + 1) * window_length];
            let mut bottom = num_bands;
            for filter in &self.filters[window][..usize::from(self.filter_count[window])] {
                let top = bottom;
                bottom = top.saturating_sub(usize::from(filter.length));
                let order = usize::from(filter.order);
                if order == 0 {
                    continue;
                }
                let start = usize::from(bands[bottom.min(limit)]);
                let end = usize::from(bands[top.min(limit)]);
                if end <= start {
                    continue;
                }
                let lpc = &filter.lpc[..order];
                let region = &mut spectrum[start..end];
                if filter.downward {
                    let length = region.len();
                    for m in 0..length {
                        let index = length - 1 - m;
                        let mut value = region[index];
                        for (j, &coefficient) in lpc[..order.min(m)].iter().enumerate() {
                            value -= region[index + j + 1] * coefficient;
                        }
                        region[index] = value;
                    }
                } else {
                    for index in 0..region.len() {
                        let mut value = region[index];
                        for (j, &coefficient) in lpc[..order.min(index)].iter().enumerate() {
                            value -= region[index - j - 1] * coefficient;
                        }
                        region[index] = value;
                    }
                }
            }
        }
    }
}
