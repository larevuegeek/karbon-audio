//! Trame TTA : pour chaque échantillon de chaque canal, un code de Rice adaptatif (deux
//! paramètres), un filtre adaptatif d'ordre 8 (signe-signe), puis une prédiction fixe
//! d'ordre 1 ; les canaux sont enfin décorrélés par différences successives. Chaque trame
//! repart d'un état neuf et se termine par le CRC-32 de ses octets. Flux de bits LSB-first.

use crate::decoder::lsb_bit_reader::LsbBitReader;
use crate::decoder::{AudioPlanes, AudioSpec, SampleFormat, invalid_data};
use crate::source::format::tta::TtaStream;
use crate::util::crc32::crc32;
use std::io;

/// Paramètre de Rice au-delà duquel le code serait incohérent.
const MAX_RICE: u32 = 30;

/// État d'un canal, remis à zéro à chaque trame.
#[derive(Debug, Clone, Copy)]
struct Channel {
    predictor: i32,
    error: i32,
    qm: [i32; 8],
    dx: [i32; 8],
    dl: [i32; 8],
    k0: u32,
    k1: u32,
    sum0: u32,
    sum1: u32,
}

impl Channel {
    fn new() -> Self {
        Self { predictor: 0, error: 0, qm: [0; 8], dx: [0; 8], dl: [0; 8], k0: 10, k1: 10, sum0: 1 << 14, sum1: 1 << 14 }
    }

    /// Adapte un paramètre de Rice à la moyenne glissante des valeurs.
    #[inline(always)]
    fn adapt(sum: &mut u32, k: &mut u32, value: u32) {
        *sum = sum.wrapping_add(value).wrapping_sub(*sum >> 4);
        if *k > 0 && u64::from(*sum) < 1u64 << (*k + 4) {
            *k -= 1;
        } else if u64::from(*sum) > 1u64 << (*k + 5) {
            *k += 1;
        }
    }

    /// Code de Rice : unaire puis `k` bits, `k1` pour les valeurs au-delà du premier palier.
    #[inline(always)]
    fn read_value(&mut self, reader: &mut LsbBitReader) -> Option<i32> {
        let mut unary = reader.read_ones(u32::MAX);
        let mut value;
        if unary == 0 {
            if self.k0 > MAX_RICE {
                return None;
            }
            value = reader.read_bits(self.k0);
        } else {
            unary -= 1;
            if self.k1 > MAX_RICE {
                return None;
            }
            value = (unary.wrapping_shl(self.k1)).wrapping_add(reader.read_bits(self.k1));
            Self::adapt(&mut self.sum1, &mut self.k1, value);
            value = value.wrapping_add(1 << self.k0);
        }
        Self::adapt(&mut self.sum0, &mut self.k0, value);
        // Repliement : 0, 1, −1, 2, −2…
        let value = value as i32;
        Some(1i32.wrapping_add((value >> 1) ^ ((value & 1) - 1)))
    }

    /// Filtre adaptatif d'ordre 8 : coefficients ajustés selon le signe de l'erreur précédente.
    #[inline(always)]
    fn filter(&mut self, value: i32, shift: u32) -> i32 {
        let (qm, dx, dl) = (&mut self.qm, &mut self.dx, &mut self.dl);
        // Sans branche (le signe de l'erreur est imprévisible) et vectorisable.
        let direction = self.error.signum();
        for (q, d) in qm.iter_mut().zip(dx.iter()) {
            *q = q.wrapping_add(d.wrapping_mul(direction));
        }
        let mut sum = 1i32 << (shift - 1);
        for (l, q) in dl.iter().zip(qm.iter()) {
            sum = sum.wrapping_add(l.wrapping_mul(*q));
        }
        dx.copy_within(1..5, 0);
        dl.copy_within(1..5, 0);
        dx[4] = (dl[4] >> 30) | 1;
        dx[5] = ((dl[5] >> 30) | 2) & !1;
        dx[6] = ((dl[6] >> 30) | 2) & !1;
        dx[7] = ((dl[7] >> 30) | 4) & !3;
        self.error = value;
        let output = value.wrapping_add(sum >> shift);
        dl[4] = dl[5].wrapping_neg();
        dl[5] = dl[6].wrapping_neg();
        dl[6] = output.wrapping_sub(dl[7]);
        dl[7] = output;
        dl[5] = dl[5].wrapping_add(dl[6]);
        dl[4] = dl[4].wrapping_add(dl[5]);
        output
    }
}

/// Prédiction fixe d'ordre 1 : `x · (2^k − 1) / 2^k`.
#[inline(always)]
fn predict(previous: i32, k: u32) -> i32 {
    ((i64::from(previous) * ((1 << k) - 1)) >> k) as i32
}

pub(crate) struct TtaFrameDecoder {
    spec: AudioSpec,
    frame_length: usize,
    /// Décalage du filtre et de la prédiction, selon la profondeur.
    filter_shift: u32,
    predict_shift: u32,
    states: Vec<Channel>,
    values: Vec<i32>,
    planes: Vec<Vec<i32>>,
}

/// Résultat d'une trame : échantillons par canal et validité du CRC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TtaOutcome {
    pub frames: usize,
    pub crc_valid: bool,
}

impl TtaFrameDecoder {
    pub(crate) fn new(stream: &TtaStream) -> Self {
        let channels = usize::from(stream.channels);
        let (filter_shift, predict_shift) = match stream.bits {
            8 => (10, 4),
            16 => (9, 5),
            _ => (10, 5),
        };
        Self {
            spec: AudioSpec {
                sample_rate: stream.sample_rate,
                channels: stream.channels,
                format: SampleFormat::Int { bits: stream.bits as u8 },
            },
            frame_length: stream.frame_length() as usize,
            filter_shift,
            predict_shift,
            states: vec![Channel::new(); channels],
            values: vec![0; channels],
            planes: vec![Vec::new(); channels],
        }
    }

    pub(crate) fn spec(&self) -> AudioSpec {
        self.spec
    }

    pub(crate) fn planes(&self) -> AudioPlanes<'_> {
        AudioPlanes::Int(&self.planes)
    }

    /// Décode une trame (CRC-32 final compris) d'au plus `samples` échantillons par canal.
    /// `last` : durée de la dernière trame d'un flux dont la taille des trames n'est pas
    /// connue (Matroska) ; une trame qui l'atteint quand il ne reste que le CRC s'arrête là.
    pub(crate) fn decode(&mut self, frame: &[u8], samples: usize, last: Option<usize>) -> io::Result<TtaOutcome> {
        if frame.len() < 4 {
            return Err(invalid_data("Trame TTA trop courte"));
        }
        let samples = samples.min(self.frame_length);
        // Un échantillon prend au moins un bit par canal : une trame trop petite est tronquée.
        let capacity = frame.len() * 8 / self.states.len();
        if last.unwrap_or(samples).min(samples) > capacity {
            return Err(invalid_data("Trame TTA tronquée"));
        }
        let (data, crc) = frame.split_at(frame.len() - 4);
        let crc_valid = crc32(data) == u32::from_le_bytes(crc.try_into().unwrap());
        for (state, plane) in self.states.iter_mut().zip(&mut self.planes) {
            *state = Channel::new();
            plane.resize(samples, 0);
        }
        let mut reader = LsbBitReader::new(frame);
        let channels = self.states.len();
        let mut decoded = samples;
        for index in 0..samples {
            for (state, value) in self.states.iter_mut().zip(self.values.iter_mut()) {
                let residual = state.read_value(&mut reader).ok_or_else(|| invalid_data("Code TTA incohérent"))?;
                let filtered = state.filter(residual, self.filter_shift);
                let sample = filtered.wrapping_add(predict(state.predictor, self.predict_shift));
                state.predictor = sample;
                *value = sample;
            }
            if channels > 1 {
                // Le dernier canal porte la moyenne ; les autres, des différences successives.
                let last = channels - 1;
                self.values[last] = self.values[last].wrapping_add(self.values[last - 1] / 2);
                for channel in (0..last).rev() {
                    self.values[channel] = self.values[channel + 1].wrapping_sub(self.values[channel]);
                }
            }
            for (plane, &value) in self.planes.iter_mut().zip(&self.values) {
                plane[index] = value;
            }
            if last == Some(index + 1) && reader.remaining_bits() / 8 == 4 {
                decoded = index + 1;
                break;
            }
            if index % 1024 == 0 && reader.overrun() {
                break;
            }
        }
        if reader.overrun() {
            return Err(invalid_data("Trame TTA tronquée"));
        }
        for plane in &mut self.planes {
            plane.truncate(decoded);
        }
        Ok(TtaOutcome { frames: decoded, crc_valid })
    }

    /// Échantillons par canal de la dernière trame décodée.
    pub(crate) fn frames(&self) -> usize {
        self.planes.first().map_or(0, Vec::len)
    }

    /// Rend muets `samples` échantillons (trame illisible).
    pub(crate) fn silence(&mut self, samples: usize) {
        for plane in &mut self.planes {
            plane.clear();
            plane.resize(samples, 0);
        }
    }

    /// Retire les `count` premiers échantillons.
    pub(crate) fn discard_front(&mut self, count: usize) {
        for plane in &mut self.planes {
            plane.drain(..count.min(plane.len()));
        }
    }
}
