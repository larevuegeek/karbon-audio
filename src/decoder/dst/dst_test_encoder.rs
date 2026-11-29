//! Encodeur DST minimal, réservé aux tests : filtres par LPC (autocorrélation des bits ±1,
//! Levinson-Durbin), tables de probabilité mesurées sur la trame, codage arithmétique inverse
//! du décodeur. Il couvre chaque chemin : trames en clair, filtres et tables communs ou par
//! canal, tables brutes ou codées (méthodes 0 à 2), demi-probabilité, segmentation.
//! Ses trames sont validées par le décodeur DST de FFmpeg (test sur fichiers réels).

use super::dst_frame::{DST_MIN_FILTER_SEGMENT, DST_MIN_PTABLE_SEGMENT, dst_bit_width};
use super::dst_prediction::{DST_INITIAL_STATUS, DstPrediction};
use super::dst_tables::{DST_FILTER_CODING, DST_PTABLE_CODING, DstTableCoding};
use crate::util::bit_writer::BitWriter;

#[derive(Debug, Clone, Copy)]
pub(crate) struct DstTestOptions {
    /// Ordre des filtres (1 à 128).
    pub order: usize,
    /// Longueur des tables de probabilité (1 à 64).
    pub ptable_length: usize,
    /// Un filtre commun à tous les canaux (par segment).
    pub shared_filter: bool,
    /// Tables de probabilité affectées séparément des filtres (une par canal et segment).
    pub separate_ptables: bool,
    pub half_probability: bool,
    /// Codage des tables : `None` brut, sinon méthode 0 à 2.
    pub coding: Option<usize>,
    /// Segments de filtre (1 à 4) et de tables (1 à 8) par canal.
    pub filter_segments: usize,
    pub ptable_segments: usize,
    /// Trame DSD en clair.
    pub plain: bool,
}

impl Default for DstTestOptions {
    fn default() -> Self {
        Self {
            order: 64,
            ptable_length: 48,
            shared_filter: false,
            separate_ptables: false,
            half_probability: false,
            coding: Some(1),
            filter_segments: 1,
            ptable_segments: 1,
            plain: false,
        }
    }
}

/// Générateur pseudo-aléatoire des tests (xorshift).
pub(crate) struct DstTestRandom(pub u64);

impl DstTestRandom {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// DSD de test : modulateur sigma-delta d'ordre 2 sur une somme de sinus (bits MSB-first).
pub(crate) fn dst_test_signal(channels: usize, bytes: usize, seed: u64) -> Vec<Vec<u8>> {
    let mut random = DstTestRandom(seed | 1);
    (0..channels)
        .map(|channel| {
            let (mut first, mut second) = (0.0f64, 0.0f64);
            let frequency = 0.0003 * (channel + 1) as f64;
            (0..bytes)
                .map(|index| {
                    let mut byte = 0u8;
                    for bit in 0..8 {
                        let t = (index * 8 + bit) as f64;
                        let dither = (random.next() % 1000) as f64 / 1e5;
                        let input = 0.4 * (t * frequency).sin() + 0.1 * (t * frequency * 7.3).sin() + dither;
                        let output = if second >= 0.0 { 1.0 } else { -1.0 };
                        first += input - output;
                        second += first - output;
                        byte = (byte << 1) | u8::from(output > 0.0);
                    }
                    byte
                })
                .collect()
        })
        .collect()
}

/// Prédiction sur un nombre quelconque de tables (calcul direct, sans déroulage).
fn dst_predict(tables: &[[i16; 256]], status: u128) -> i16 {
    let mut sum = 0i32;
    for (index, table) in tables.iter().enumerate() {
        sum += i32::from(table[(status >> (8 * index)) as u8 as usize]);
    }
    sum as i16
}

/// Bit `index` d'un plan MSB-first.
fn bit(plane: &[u8], index: usize) -> bool {
    plane[index / 8] >> (7 - index % 8) & 1 == 1
}

/// Plan en mots de 64 bits (MSB-first), complété par un mot nul.
fn plane_words(plane: &[u8]) -> Vec<u64> {
    let mut words: Vec<u64> = plane
        .chunks(8)
        .map(|chunk| {
            let mut bytes = [0u8; 8];
            bytes[..chunk.len()].copy_from_slice(chunk);
            u64::from_be_bytes(bytes)
        })
        .collect();
    words.push(0);
    words
}

/// 64 bits à partir du bit `position`.
fn window(words: &[u64], position: usize) -> u64 {
    let (word, shift) = (position / 64, position % 64);
    if shift == 0 { words[word] } else { (words[word] << shift) | (words[word + 1] >> (64 - shift)) }
}

/// Autocorrélation des bits ±1 sur `range` (octets), décalages 0 à `order`.
fn autocorrelation(words: &[u64], range: std::ops::Range<usize>, order: usize, sums: &mut [f64]) {
    let end = range.end * 8;
    for (lag, sum) in sums.iter_mut().enumerate().take(order + 1) {
        let mut agreements = 0i64;
        let mut position = (range.start * 8).max(lag);
        while position < end {
            let count = (end - position).min(64);
            let same = !(window(words, position) ^ window(words, position - lag)) >> (64 - count);
            agreements += 2 * i64::from(same.count_ones()) - count as i64;
            position += count;
        }
        *sum += agreements as f64;
    }
}

/// Coefficients de prédiction (Levinson-Durbin), quantifiés sur 9 bits signés.
fn quantized_lpc(sums: &[f64], order: usize) -> Vec<i32> {
    let mut lpc = vec![0.0f64; order + 1];
    let mut error = sums[0];
    for step in 1..=order {
        if error <= 1e-9 {
            break;
        }
        let mut accumulator = sums[step];
        for index in 1..step {
            accumulator -= lpc[index] * sums[step - index];
        }
        let reflection = accumulator / error;
        let previous = lpc.clone();
        lpc[step] = reflection;
        for index in 1..step {
            lpc[index] = previous[index] - reflection * previous[step - index];
        }
        error *= 1.0 - reflection * reflection;
    }
    let largest = lpc[1..].iter().fold(0.0f64, |largest, value| largest.max(value.abs()));
    let scale = if largest > 0.0 { (200.0 / largest).min(4096.0) } else { 1.0 };
    let mut coefficients: Vec<i32> = lpc[1..].iter().map(|value| ((value * scale).round() as i32).clamp(-256, 255)).collect();
    if coefficients.iter().all(|&value| value == 0) {
        coefficients[0] = 1;
    }
    coefficients
}

fn write_raw(writer: &mut BitWriter, coding: &DstTableCoding, value: i32) {
    if coding.signed {
        writer.write_signed(value, coding.value_bits);
    } else {
        writer.write((value - 1) as u32, coding.value_bits);
    }
}

fn write_table(writer: &mut BitWriter, coding: &DstTableCoding, values: &[i32], method: Option<usize>) {
    writer.write((values.len() - 1) as u32, coding.length_bits);
    let Some(method) = method.filter(|&method| method < values.len()) else {
        writer.write(0, 1);
        for &value in values {
            write_raw(writer, coding, value);
        }
        return;
    };
    writer.write(1, 1);
    writer.write(method as u32, 2);
    for &value in &values[..=method] {
        write_raw(writer, coding, value);
    }
    let residuals: Vec<i32> = (method + 1..values.len())
        .map(|index| {
            let prediction: i32 = (0..=method)
                .map(|order| coding.prediction[method][order] * values[index - order - 1])
                .sum();
            values[index] + ((prediction + 4) >> 3)
        })
        .collect();
    let cost = |parameter: u32| -> u64 {
        residuals
            .iter()
            .map(|&residual| u64::from(residual.unsigned_abs() >> parameter) + 1 + u64::from(parameter) + u64::from(residual != 0))
            .sum()
    };
    let parameter = (0..8).min_by_key(|&parameter| cost(parameter)).unwrap_or(0);
    writer.write(parameter, 3);
    for residual in residuals {
        let magnitude = residual.unsigned_abs();
        writer.write_unary(magnitude >> parameter);
        writer.write(magnitude, parameter);
        if residual != 0 {
            writer.write(u32::from(residual < 0), 1);
        }
    }
}

/// Codeur arithmétique inverse de `DstArithmeticDecoder` (registres de 12 bits, retenue
/// propagée dans les bits déjà écrits).
struct ArithmeticEncoder {
    bits: Vec<u8>,
    low: u32,
    range: u32,
}

impl ArithmeticEncoder {
    fn new() -> Self {
        // Premier bit des données arithmétiques, ignoré par le décodeur.
        Self { bits: vec![0], low: 0, range: 4095 }
    }

    fn encode(&mut self, probability: u32, lower: bool) {
        let upper = ((self.range >> 8) | ((self.range >> 7) & 1)) * probability;
        let bottom = self.range - upper;
        if lower {
            self.range = bottom;
        } else {
            self.low += bottom;
            self.range = upper;
            if self.low >= 4096 {
                self.low -= 4096;
                for bit in self.bits.iter_mut().rev() {
                    *bit ^= 1;
                    if *bit == 1 {
                        break;
                    }
                }
            }
        }
        while self.range < 2048 {
            self.range <<= 1;
            self.bits.push((self.low >> 11) as u8 & 1);
            self.low = (self.low << 1) & 0xFFF;
        }
    }

    fn finish(mut self, writer: &mut BitWriter) {
        for shift in (0..12).rev() {
            self.bits.push((self.low >> shift) as u8 & 1);
        }
        // Les zéros finaux sont implicites pour le décodeur.
        while self.bits.last() == Some(&0) && self.bits.len() > 1 {
            self.bits.pop();
        }
        for &bit in &self.bits {
            writer.write(u32::from(bit), 1);
        }
    }
}

/// Segments égaux (multiples de `resolution` octets) : débuts en octets.
fn segment_starts(frame_bytes: usize, segments: usize, resolution: usize) -> Vec<usize> {
    let length = frame_bytes / segments / resolution * resolution;
    (0..segments).map(|index| index * length).collect()
}

fn write_segmentation(writer: &mut BitWriter, frame_bytes: usize, starts: &[usize], resolution: usize, min_segment: usize) {
    // Même segmentation pour tous les canaux.
    writer.write(1, 1);
    let largest = frame_bytes - min_segment / 8;
    let mut available = largest;
    for (index, pair) in starts.windows(2).enumerate() {
        writer.write(0, 1);
        if index == 0 {
            writer.write(resolution as u32, dst_bit_width(largest));
        }
        let length = pair[1] - pair[0];
        writer.write((length / resolution) as u32, dst_bit_width(available / resolution));
        available -= length;
    }
    writer.write(1, 1);
}

/// Affectation : `tables[canal][segment]`, numéros croissants dans l'ordre de lecture.
fn write_mapping(writer: &mut BitWriter, tables: &[Vec<usize>], shared: bool) {
    writer.write(u32::from(shared), 1);
    let mut count = 1;
    for (channel, segments) in tables.iter().enumerate().take(if shared { 1 } else { tables.len() }) {
        for (segment, &table) in segments.iter().enumerate() {
            if channel == 0 && segment == 0 {
                continue;
            }
            writer.write(table as u32, dst_bit_width(count));
            count = count.max(table + 1);
        }
    }
}

/// Segment de `starts` contenant l'octet `byte`.
fn segment_of(starts: &[usize], byte: usize) -> usize {
    starts.iter().rposition(|&start| start <= byte).unwrap_or(0)
}

/// Encode une trame (`planes` : `frame_bytes` octets MSB-first par canal).
pub(crate) fn encode_dst_frame(planes: &[Vec<u8>], frame_bytes: usize, options: &DstTestOptions) -> Vec<u8> {
    let channels = planes.len();
    if options.plain {
        let mut frame = vec![0u8];
        for index in 0..frame_bytes {
            frame.extend(planes.iter().map(|plane| plane[index]));
        }
        return frame;
    }
    let resolution = 8;
    let filter_starts = segment_starts(frame_bytes, options.filter_segments, resolution);
    let ptable_starts = segment_starts(frame_bytes, options.ptable_segments, resolution);
    let filter_segments = filter_starts.len();
    let ptable_segments = ptable_starts.len();
    let filter_of = |channel: usize, segment: usize| {
        if options.shared_filter { segment } else { channel * filter_segments + segment }
    };
    let filter_count = if options.shared_filter { filter_segments } else { channels * filter_segments };
    let separate = options.separate_ptables || ptable_segments != filter_segments;
    let ptable_of = |channel: usize, segment: usize| {
        if separate { channel * ptable_segments + segment } else { filter_of(channel, segment) }
    };
    let ptable_count = if separate { channels * ptable_segments } else { filter_count };

    // Filtres : LPC sur les segments affectés à chaque filtre.
    let order = options.order.clamp(1, 128);
    let words: Vec<Vec<u64>> = planes.iter().map(|plane| plane_words(&plane[..frame_bytes])).collect();
    let mut filters = Vec::with_capacity(filter_count);
    for filter in 0..filter_count {
        let mut sums = vec![0.0f64; order + 1];
        for (channel, words) in words.iter().enumerate() {
            for segment in 0..filter_segments {
                if filter_of(channel, segment) == filter {
                    let end = filter_starts.get(segment + 1).copied().unwrap_or(frame_bytes);
                    autocorrelation(words, filter_starts[segment]..end, order, &mut sums);
                }
            }
        }
        filters.push(quantized_lpc(&sums, order));
    }
    let mut prediction = DstPrediction::new(filter_count);
    for (index, coefficients) in filters.iter().enumerate() {
        prediction.build(index, coefficients);
    }
    let half_limit = |channel: usize| {
        if options.half_probability { filters[filter_of(channel, 0)].len() } else { 0 }
    };

    // Probabilités mesurées : erreurs de prédiction par tranche de |prédiction| / 8.
    let length = options.ptable_length.clamp(1, 64);
    let mut counts = vec![[0u64; 2]; ptable_count * length];
    let visit = |callback: &mut dyn FnMut(usize, usize, i16, bool)| {
        for (channel, plane) in planes.iter().enumerate() {
            let mut status = DST_INITIAL_STATUS;
            for index in 0..frame_bytes * 8 {
                let filter = filter_of(channel, segment_of(&filter_starts, index / 8));
                let predict = dst_predict(&prediction.filter(filter)[..prediction.used(filter)], status);
                let value = bit(plane, index);
                callback(channel, index, predict, value);
                status = (status << 1) | u128::from(value);
            }
        }
    };
    visit(&mut |channel, index, predict, value| {
        if index >= half_limit(channel) {
            let table = ptable_of(channel, segment_of(&ptable_starts, index / 8));
            let slot = ((i32::from(predict).unsigned_abs() >> 3) as usize).min(length - 1);
            counts[table * length + slot][usize::from(value != (predict >= 0))] += 1;
        }
    });
    let ptables: Vec<Vec<i32>> = (0..ptable_count)
        .map(|table| {
            counts[table * length..(table + 1) * length]
                .iter()
                .map(|&[hits, misses]| {
                    let total = hits + misses;
                    (misses * 256 + total / 2).checked_div(total).map_or(1, |value| value.clamp(1, 128) as i32)
                })
                .collect()
        })
        .collect();

    // En-tête.
    let mut writer = BitWriter::with_capacity(frame_bytes * channels);
    writer.write(1, 1);
    writer.write(u32::from(!separate || ptable_segments == filter_segments), 1);
    write_segmentation(&mut writer, frame_bytes, &filter_starts, resolution, DST_MIN_FILTER_SEGMENT);
    if ptable_segments != filter_segments {
        write_segmentation(&mut writer, frame_bytes, &ptable_starts, resolution, DST_MIN_PTABLE_SEGMENT);
    }
    writer.write(u32::from(!separate), 1);
    let filter_map: Vec<Vec<usize>> =
        (0..channels).map(|channel| (0..filter_segments).map(|segment| filter_of(channel, segment)).collect()).collect();
    write_mapping(&mut writer, &filter_map, options.shared_filter);
    if separate {
        let ptable_map: Vec<Vec<usize>> =
            (0..channels).map(|channel| (0..ptable_segments).map(|segment| ptable_of(channel, segment)).collect()).collect();
        write_mapping(&mut writer, &ptable_map, false);
    }
    for _ in 0..channels {
        writer.write(u32::from(options.half_probability), 1);
    }
    for coefficients in &filters {
        write_table(&mut writer, &DST_FILTER_CODING, coefficients, options.coding);
    }
    for table in &ptables {
        write_table(&mut writer, &DST_PTABLE_CODING, table, options.coding);
    }

    // Données arithmétiques, échantillon par échantillon puis canal par canal.
    let mut encoder = ArithmeticEncoder::new();
    let first = filters[0][0] as u32 & 0x7F;
    encoder.encode((first.reverse_bits() >> 25) + 1, true);
    let mut statuses = vec![DST_INITIAL_STATUS; channels];
    for index in 0..frame_bytes * 8 {
        for (channel, plane) in planes.iter().enumerate() {
            let filter = filter_of(channel, segment_of(&filter_starts, index / 8));
            let predict = dst_predict(&prediction.filter(filter)[..prediction.used(filter)], statuses[channel]);
            let value = bit(plane, index);
            let probability = if index < half_limit(channel) {
                128
            } else {
                let table = ptable_of(channel, segment_of(&ptable_starts, index / 8));
                let slot = ((i32::from(predict).unsigned_abs() >> 3) as usize).min(length - 1);
                ptables[table][slot] as u32
            };
            encoder.encode(probability, value == (predict >= 0));
            statuses[channel] = (statuses[channel] << 1) | u128::from(value);
        }
    }
    encoder.finish(&mut writer);
    writer.align_and_flush();
    writer.bytes().to_vec()
}

/// Encode une trame et la remplace par une trame en clair si elle n'est pas plus courte.
pub(crate) fn encode_dst_frame_or_plain(planes: &[Vec<u8>], frame_bytes: usize, options: &DstTestOptions) -> Vec<u8> {
    let coded = encode_dst_frame(planes, frame_bytes, options);
    if coded.len() > frame_bytes * planes.len() {
        encode_dst_frame(planes, frame_bytes, &DstTestOptions { plain: true, ..*options })
    } else {
        coded
    }
}

fn push_chunk(target: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    target.extend_from_slice(id);
    target.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    target.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        target.push(0);
    }
}

/// Index `DSTI` : absent, position du chunk `DSTF` ou de ses données.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DstTestIndex {
    None,
    Chunk,
    Data,
}

/// DSDIFF compressé en DST : `FRTE`, trames `DSTF` (suivies d'un `DSTC` si `crc`), `DSTI`.
pub(crate) fn dst_test_file(
    sample_rate: u32,
    channels: u16,
    frames: &[Vec<u8>],
    frame_count: u32,
    crc: bool,
    index: DstTestIndex,
) -> Vec<u8> {
    let mut property = b"SND ".to_vec();
    push_chunk(&mut property, b"FS  ", &sample_rate.to_be_bytes());
    let mut ids = channels.to_be_bytes().to_vec();
    for channel in 0..channels {
        ids.extend_from_slice(if channels == 2 { [b"SLFT", b"SRGT"][usize::from(channel)] } else { b"C   " });
    }
    push_chunk(&mut property, b"CHNL", &ids);
    push_chunk(&mut property, b"CMPR", b"DST \x0bDST Encoded");
    let mut body = b"DSD ".to_vec();
    push_chunk(&mut body, b"FVER", &0x0105_0000u32.to_be_bytes());
    push_chunk(&mut body, b"PROP", &property);
    let dst_start = 12 + body.len() as u64 + 12;
    let mut dst = Vec::new();
    let mut rate = frame_count.to_be_bytes().to_vec();
    rate.extend_from_slice(&75u16.to_be_bytes());
    push_chunk(&mut dst, b"FRTE", &rate);
    let mut entries = Vec::new();
    for frame in frames {
        let offset = dst_start + dst.len() as u64;
        entries.extend_from_slice(&(if index == DstTestIndex::Data { offset + 12 } else { offset }).to_be_bytes());
        entries.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        push_chunk(&mut dst, b"DSTF", frame);
        if crc {
            push_chunk(&mut dst, b"DSTC", &[0, 0, 0, 0]);
        }
    }
    push_chunk(&mut body, b"DST ", &dst);
    if index != DstTestIndex::None {
        push_chunk(&mut body, b"DSTI", &entries);
    }
    let mut file = Vec::new();
    push_chunk(&mut file, b"FRM8", &body);
    file
}
