//! Encodeur TTA minimal pour les tests : il inverse pas à pas le décodeur (décorrélation des
//! canaux, prédiction fixe, filtre adaptatif, codes de Rice adaptatifs) et écrit l'en-tête,
//! la table des trames et les CRC-32. Les fichiers produits sont aussi lus à l'identique
//! par FFmpeg.

use crate::source::format::tta::TtaStream;
use crate::util::crc32::crc32;

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    accumulator: u64,
    count: u32,
}

impl BitWriter {
    fn put(&mut self, value: u32, bits: u32) {
        for bit in 0..bits {
            self.accumulator |= u64::from((value >> bit) & 1) << self.count;
            self.count += 1;
            if self.count == 8 {
                self.bytes.push(self.accumulator as u8);
                self.accumulator = 0;
                self.count = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push(self.accumulator as u8);
        }
        self.bytes
    }
}

/// État d'un canal, symétrique de celui du décodeur.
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

fn adapt(sum: &mut u32, k: &mut u32, value: u32) {
    *sum = sum.wrapping_add(value).wrapping_sub(*sum >> 4);
    if *k > 0 && u64::from(*sum) < 1u64 << (*k + 4) {
        *k -= 1;
    } else if u64::from(*sum) > 1u64 << (*k + 5) {
        *k += 1;
    }
}

impl Channel {
    fn new() -> Self {
        Self { predictor: 0, error: 0, qm: [0; 8], dx: [0; 8], dl: [0; 8], k0: 10, k1: 10, sum0: 1 << 14, sum1: 1 << 14 }
    }

    /// Entrée du filtre qui produit `output`, avec la même évolution d'état que le décodeur.
    fn unfilter(&mut self, output: i32, shift: u32) -> i32 {
        let direction = self.error.signum();
        for (q, d) in self.qm.iter_mut().zip(self.dx.iter()) {
            *q = q.wrapping_add(d.wrapping_mul(direction));
        }
        let mut sum = 1i32 << (shift - 1);
        for (l, q) in self.dl.iter().zip(self.qm.iter()) {
            sum = sum.wrapping_add(l.wrapping_mul(*q));
        }
        let (dx, dl) = (&mut self.dx, &mut self.dl);
        dx.copy_within(1..5, 0);
        dl.copy_within(1..5, 0);
        dx[4] = (dl[4] >> 30) | 1;
        dx[5] = ((dl[5] >> 30) | 2) & !1;
        dx[6] = ((dl[6] >> 30) | 2) & !1;
        dx[7] = ((dl[7] >> 30) | 4) & !3;
        let input = output.wrapping_sub(sum >> shift);
        self.error = input;
        dl[4] = dl[5].wrapping_neg();
        dl[5] = dl[6].wrapping_neg();
        dl[6] = output.wrapping_sub(dl[7]);
        dl[7] = output;
        dl[5] = dl[5].wrapping_add(dl[6]);
        dl[4] = dl[4].wrapping_add(dl[5]);
        input
    }

    fn write_value(&mut self, writer: &mut BitWriter, residual: i32) {
        let value = if residual > 0 { (residual as u32) * 2 - 1 } else { residual.unsigned_abs() * 2 };
        if value < 1 << self.k0 {
            writer.put(0, 1);
            writer.put(value, self.k0);
            adapt(&mut self.sum0, &mut self.k0, value);
        } else {
            let rest = value - (1 << self.k0);
            let unary = (rest >> self.k1) + 1;
            for _ in 0..unary {
                writer.put(1, 1);
            }
            writer.put(0, 1);
            writer.put(rest & ((1 << self.k1) - 1), self.k1);
            adapt(&mut self.sum1, &mut self.k1, rest);
            adapt(&mut self.sum0, &mut self.k0, value);
        }
    }
}

/// Trame (CRC-32 compris) de `planes[..][range]`.
pub(crate) fn encode_frame(stream: &TtaStream, planes: &[Vec<i32>], range: std::ops::Range<usize>) -> Vec<u8> {
    let (filter_shift, predict_shift) = match stream.bits {
        8 => (10, 4),
        16 => (9, 5),
        _ => (10, 5),
    };
    let channels = planes.len();
    let mut states: Vec<Channel> = (0..channels).map(|_| Channel::new()).collect();
    let mut writer = BitWriter::default();
    let mut coded = vec![0i32; channels];
    for index in range {
        // Inverse de la décorrélation : différences successives, moyenne sur le dernier canal.
        for channel in 0..channels {
            coded[channel] = planes[channel][index];
        }
        if channels > 1 {
            for channel in 0..channels - 1 {
                coded[channel] = planes[channel + 1][index].wrapping_sub(planes[channel][index]);
            }
            coded[channels - 1] = planes[channels - 1][index].wrapping_sub(coded[channels - 2] / 2);
        }
        for (state, &sample) in states.iter_mut().zip(&coded) {
            let predicted = ((i64::from(state.predictor) * ((1 << predict_shift) - 1)) >> predict_shift) as i32;
            state.predictor = sample;
            let filtered = sample.wrapping_sub(predicted);
            let residual = state.unfilter(filtered, filter_shift);
            state.write_value(&mut writer, residual);
        }
    }
    let mut frame = writer.finish();
    let crc = crc32(&frame);
    frame.extend(crc.to_le_bytes());
    frame
}

/// En-tête de 22 octets avec son CRC-32 (`format` 1 : simple).
pub(crate) fn encode_header(stream: &TtaStream, format: u16) -> Vec<u8> {
    let mut header = b"TTA1".to_vec();
    header.extend(format.to_le_bytes());
    header.extend(stream.channels.to_le_bytes());
    header.extend(stream.bits.to_le_bytes());
    header.extend(stream.sample_rate.to_le_bytes());
    header.extend((stream.total_samples as u32).to_le_bytes());
    let crc = crc32(&header);
    header.extend(crc.to_le_bytes());
    header
}

/// Fichier complet : en-tête, table des trames et son CRC-32, trames.
pub(crate) fn encode_tta(sample_rate: u32, bits: u16, planes: &[Vec<i32>]) -> Vec<u8> {
    let stream = TtaStream { channels: planes.len() as u16, bits, sample_rate, total_samples: planes[0].len() as u64 };
    let length = stream.frame_length() as usize;
    let frames: Vec<Vec<u8>> = (0..planes[0].len())
        .step_by(length)
        .map(|start| encode_frame(&stream, planes, start..(start + length).min(planes[0].len())))
        .collect();
    let mut file = encode_header(&stream, 1);
    let table: Vec<u8> = frames.iter().flat_map(|frame| (frame.len() as u32).to_le_bytes()).collect();
    let crc = crc32(&table);
    file.extend(table);
    file.extend(crc.to_le_bytes());
    for frame in frames {
        file.extend(frame);
    }
    file
}

/// Signal pseudo-aléatoire filtré de `bits` bits, avec des silences intercalés.
pub(crate) fn test_signal(len: usize, bits: u32, seed: u64) -> Vec<i32> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    let max = (1i64 << (bits - 1)) - 1;
    let mut smooth = 0i64;
    (0..len)
        .map(|index| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let noise = ((state >> 33) as i64 & 0xFFFF) - 0x8000;
            smooth = (smooth * 7 + noise * (max >> 15).max(1)) / 8;
            if (index / 900) % 5 == 4 { 0 } else { smooth.clamp(-max - 1, max) as i32 }
        })
        .collect()
}
