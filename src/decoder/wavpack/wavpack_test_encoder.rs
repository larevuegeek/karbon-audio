//! Encodeur WavPack minimal pour les tests : PCM entier sans perte, mono ou stéréo (avec ou
//! sans stéréo conjointe), passes de décorrélation choisies, suites de zéros, un ou plusieurs
//! blocs par trame. Il inverse pas à pas le décodeur : décorrélation de la dernière passe à
//! la première, puis codeur entropique guidé par l'état du décodeur (lecture des médianes et
//! des indicateurs « holding » avant d'écrire chaque compte).

use super::wavpack_math::{exp2s, log2};
use crate::source::format::wavpack::{FINAL_BLOCK, INITIAL_BLOCK, JOINT_STEREO, MONO_FLAG};

/// Écriture de bits LSB-first.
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

    fn ones(&mut self, count: u32) {
        for _ in 0..count {
            self.put(1, 1);
        }
    }

    /// Complète au mot de 16 bits, comme l'encodeur de référence.
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push(self.accumulator as u8);
        }
        if self.bytes.len() % 2 == 1 {
            self.bytes.push(0);
        }
        self.bytes
    }
}

/// Paramètres d'une passe : terme (1 à 8, 17, 18, −1 à −3) et pas d'adaptation (0 à 7).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TestPass {
    pub term: i32,
    pub delta: i32,
}

#[derive(Debug, Clone)]
pub(crate) struct TestWavPack {
    pub sample_rate: u32,
    /// Octets par échantillon (1 à 4).
    pub bytes: u8,
    pub joint_stereo: bool,
    /// Passes dans l'ordre du fichier (la dernière est appliquée en premier au décodage).
    pub passes: Vec<TestPass>,
    pub block_samples: usize,
}

impl Default for TestWavPack {
    fn default() -> Self {
        Self {
            sample_rate: 44_100,
            bytes: 2,
            joint_stereo: false,
            passes: vec![TestPass { term: 18, delta: 2 }, TestPass { term: 17, delta: 2 }, TestPass { term: 2, delta: 2 }],
            block_samples: 4096,
        }
    }
}

fn apply_weight(weight: i32, sample: i32) -> i32 {
    ((i64::from(weight) * i64::from(sample) + 512) >> 10) as i32
}

fn update_weight(weight: &mut i32, delta: i32, source: i32, residual: i32) {
    if source != 0 && residual != 0 {
        *weight += if (source ^ residual) < 0 { -delta } else { delta };
    }
}

fn update_weight_clip(weight: &mut i32, delta: i32, source: i32, residual: i32) {
    if source != 0 && residual != 0 {
        *weight = if (source ^ residual) < 0 { (*weight - delta).max(-1024) } else { (*weight + delta).min(1024) };
    }
}

/// Résidus d'une passe d'un canal (sources tirées des sorties `output` de la passe).
fn channel_residuals(term: i32, delta: i32, output: &[i32]) -> Vec<i32> {
    let mut weight = 0;
    let mut residuals = Vec::with_capacity(output.len());
    for index in 0..output.len() {
        let past = |back: usize| if index >= back { output[index - back] } else { 0 };
        let source = match term {
            17 => past(1).wrapping_mul(2).wrapping_sub(past(2)),
            18 => past(1).wrapping_mul(3).wrapping_sub(past(2)) >> 1,
            _ => past(term as usize),
        };
        let residual = output[index].wrapping_sub(apply_weight(weight, source));
        update_weight(&mut weight, delta, source, residual);
        residuals.push(residual);
    }
    residuals
}

/// Résidus d'une passe stéréo croisée (termes négatifs) ; historique initial nul.
fn cross_residuals(term: i32, delta: i32, left: &[i32], right: &[i32]) -> (Vec<i32>, Vec<i32>) {
    let (mut weight_a, mut weight_b) = (0, 0);
    let (mut last_a, mut last_b) = (0, 0);
    let mut out = (Vec::new(), Vec::new());
    for (&l, &r) in left.iter().zip(right) {
        let (residual_l, residual_r);
        match term {
            -1 => {
                residual_l = l.wrapping_sub(apply_weight(weight_a, last_a));
                update_weight_clip(&mut weight_a, delta, last_a, residual_l);
                residual_r = r.wrapping_sub(apply_weight(weight_b, l));
                update_weight_clip(&mut weight_b, delta, l, residual_r);
                last_a = r;
            }
            -2 => {
                residual_r = r.wrapping_sub(apply_weight(weight_b, last_b));
                update_weight_clip(&mut weight_b, delta, last_b, residual_r);
                residual_l = l.wrapping_sub(apply_weight(weight_a, r));
                update_weight_clip(&mut weight_a, delta, r, residual_l);
                last_b = l;
            }
            _ => {
                residual_r = r.wrapping_sub(apply_weight(weight_b, last_b));
                update_weight_clip(&mut weight_b, delta, last_b, residual_r);
                let source = last_a;
                last_a = r;
                residual_l = l.wrapping_sub(apply_weight(weight_a, source));
                update_weight_clip(&mut weight_a, delta, source, residual_l);
                last_b = l;
            }
        }
        out.0.push(residual_l);
        out.1.push(residual_r);
    }
    out
}

/// État des médianes, identique à celui du décodeur.
#[derive(Clone, Copy, Default)]
struct Medians([u32; 3]);

impl Medians {
    fn get(&self, index: usize) -> u32 {
        (self.0[index] >> 4) + 1
    }
    fn inc(&mut self, index: usize) {
        let divisor = 128 >> index;
        self.0[index] += (self.0[index] + divisor) / divisor * 5;
    }
    fn dec(&mut self, index: usize) {
        let divisor = 128 >> index;
        self.0[index] -= (self.0[index] + divisor - 2) / divisor * 2;
    }

    /// Nombre de bits à 1 de `magnitude`, sans modifier l'état.
    fn ones(&self, magnitude: u32) -> u32 {
        if magnitude < self.get(0) {
            return 0;
        }
        let rest = magnitude - self.get(0);
        if rest < self.get(1) {
            return 1;
        }
        let rest = rest - self.get(1);
        if rest < self.get(2) { 2 } else { 2 + rest / self.get(2) }
    }

    /// Intervalle `low..=high` du compte `ones`, avec mise à jour.
    fn interval(&mut self, ones: u32) -> (u32, u32) {
        if ones == 0 {
            let high = self.get(0) - 1;
            self.dec(0);
            return (0, high);
        }
        let mut low = self.get(0);
        self.inc(0);
        if ones == 1 {
            let high = low + self.get(1) - 1;
            self.dec(1);
            return (low, high);
        }
        low += self.get(1);
        self.inc(1);
        if ones == 2 {
            let high = low + self.get(2) - 1;
            self.dec(2);
            return (low, high);
        }
        low += (ones - 2) * self.get(2);
        let high = low + self.get(2) - 1;
        self.inc(2);
        (low, high)
    }
}

fn magnitude(value: i32) -> u32 {
    if value < 0 { !value as u32 } else { value as u32 }
}

/// Compte d'échappement : longueur unaire puis bits de la valeur sans son bit fort.
fn put_escape(writer: &mut BitWriter, value: u32) {
    let bits = 32 - value.leading_zeros();
    writer.ones(bits);
    writer.put(0, 1);
    if bits >= 2 {
        writer.put(value & ((1 << (bits - 1)) - 1), bits - 1);
    }
}

/// Médianes initiales d'un canal (`ID_ENTROPY_VARS`, valeurs logarithmiques) : de l'ordre
/// de 16 fois l'amplitude moyenne des premiers résidus, comme le ferait un encodeur rodé.
fn initial_medians(values: impl Iterator<Item = i32>) -> [i16; 3] {
    let magnitudes: Vec<u64> = values.take(256).map(|value| u64::from(magnitude(value))).collect();
    let mean = magnitudes.iter().sum::<u64>() / magnitudes.len().max(1) as u64;
    let coded = log2((mean * 16).min(u64::from(u32::MAX >> 1)) as u32) as i16;
    [coded, coded, coded]
}

/// Code les résidus (entrelacés en stéréo) en suivant pas à pas l'état du décodeur.
fn encode_words(values: &[i32], stereo: bool, initial: [[i16; 3]; 2]) -> Vec<u8> {
    let mut writer = BitWriter::default();
    let mut medians = initial.map(|coded| Medians(coded.map(|value| exp2s(i32::from(value)) as u32)));
    let (mut holding_one, mut holding_zero) = (false, false);
    let channel_of = |index: usize| if stereo { index & 1 } else { 0 };
    let mut index = 0;
    while index < values.len() {
        let channel = channel_of(index);
        if medians[0].0[0] < 2 && medians[1].0[0] < 2 && !holding_zero && !holding_one {
            let run = values[index..].iter().take_while(|&&value| value == 0).count() as u32;
            put_escape(&mut writer, run);
            if run > 0 {
                medians = [Medians::default(); 2];
                index += run as usize;
                if index >= values.len() {
                    break;
                }
            }
        }
        let channel = if index < values.len() { channel_of(index) } else { channel };
        let value = values[index];
        let ones = medians[channel].ones(magnitude(value));
        if holding_zero {
            assert_eq!(ones, 0, "compte implicite non nul");
            holding_zero = false;
        } else {
            // Le bit de poids faible annonce si le compte suivant est non nul.
            let next = values.get(index + 1).map_or(0, |&next| {
                let next_channel = channel_of(index + 1);
                let mut state = medians[next_channel];
                if next_channel == channel {
                    state.interval(ones);
                }
                state.ones(magnitude(next))
            });
            let base = ones - u32::from(holding_one);
            let count = base * 2 + u32::from(next > 0);
            if count >= 16 {
                writer.ones(16);
                writer.put(0, 1);
                put_escape(&mut writer, count - 16);
            } else {
                writer.ones(count);
                writer.put(0, 1);
            }
            holding_one = next > 0;
            holding_zero = !holding_one;
        }
        let (low, high) = medians[channel].interval(ones);
        let max = high - low;
        let code = magnitude(value) - low;
        if max >= 2 {
            let bits = 32 - max.leading_zeros();
            let extras = (1 << bits) - max - 1;
            if code < extras {
                writer.put(code, bits - 1);
            } else {
                writer.put((code + extras) >> 1, bits - 1);
                writer.put((code + extras) & 1, 1);
            }
        } else if max == 1 {
            writer.put(code, 1);
        }
        writer.put(u32::from(value < 0), 1);
        index += 1;
    }
    writer.finish()
}

/// Sous-bloc de métadonnées (taille en mots, impaire signalée).
fn sub_block(id: u8, content: &[u8]) -> Vec<u8> {
    let words = content.len().div_ceil(2);
    let odd = if content.len() % 2 == 1 { 0x40 } else { 0 };
    let mut bytes = if words > 255 {
        vec![id | odd | 0x80, words as u8, (words >> 8) as u8, (words >> 16) as u8]
    } else {
        vec![id | odd, words as u8]
    };
    bytes.extend_from_slice(content);
    if odd != 0 {
        bytes.push(0);
    }
    bytes
}

/// Un bloc d'un ou deux canaux ; `first` (indice du premier échantillon) et `flags` de
/// position (`INITIAL_BLOCK`, `FINAL_BLOCK`) donnés par l'appelant.
pub(crate) fn encode_block(options: &TestWavPack, channels: &[&[i32]], first: u64, total: u64, position_flags: u32, extra: &[u8]) -> Vec<u8> {
    let stereo = channels.len() == 2;
    let samples = channels[0].len();
    let (mut left, mut right) = (channels[0].to_vec(), channels.get(1).map(|plane| plane.to_vec()).unwrap_or_default());
    let crc = if stereo {
        left.iter().zip(&right).fold(u32::MAX, |crc, (&l, &r)| crc.wrapping_mul(3).wrapping_add(l as u32).wrapping_mul(3).wrapping_add(r as u32))
    } else {
        left.iter().fold(u32::MAX, |crc, &value| crc.wrapping_mul(3).wrapping_add(value as u32))
    };
    let joint = stereo && options.joint_stereo;
    if joint {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let mid = l.wrapping_sub(*r);
            *r = r.wrapping_add(mid >> 1);
            *l = mid;
        }
    }
    // Le décodeur applique les passes du dernier octet au premier : l'encodeur les défait
    // dans l'ordre du fichier.
    for pass in &options.passes {
        if pass.term < 0 {
            let (l, r) = cross_residuals(pass.term, pass.delta, &left, &right);
            left = l;
            right = r;
        } else {
            left = channel_residuals(pass.term, pass.delta, &left);
            if stereo {
                right = channel_residuals(pass.term, pass.delta, &right);
            }
        }
    }
    let values: Vec<i32> = if stereo { left.iter().zip(&right).flat_map(|(&l, &r)| [l, r]).collect() } else { left };
    let terms: Vec<u8> = options.passes.iter().map(|pass| ((pass.term + 5) as u8) | ((pass.delta as u8) << 5)).collect();
    let step = if stereo { 2 } else { 1 };
    let mut initial = [[0i16; 3]; 2];
    for (channel, medians) in initial.iter_mut().enumerate().take(step) {
        *medians = initial_medians(values.iter().skip(channel).step_by(step).copied());
    }
    let entropy: Vec<u8> = initial[..step].iter().flatten().flat_map(|value| value.to_le_bytes()).collect();
    // Poids et historiques initiaux nuls, écrits explicitement (FFmpeg les exige).
    let weights = vec![0u8; options.passes.len() * step];
    let history: usize = options
        .passes
        .iter()
        .map(|pass| match pass.term {
            17 | 18 => 2 * step,
            term if term < 0 => 2,
            term => term as usize * step,
        })
        .sum();
    let mut data = sub_block(0x02, &terms);
    data.extend(sub_block(0x03, &weights));
    data.extend(sub_block(0x04, &vec![0u8; history * 2]));
    data.extend(sub_block(0x05, &entropy));
    data.extend_from_slice(extra);
    data.extend(sub_block(0x0A, &encode_words(&values, stereo, initial)));
    let rate_index = [6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 192000]
        .iter()
        .position(|&rate| rate == options.sample_rate)
        .unwrap_or(15) as u32;
    let mut flags = u32::from(options.bytes - 1) | position_flags | rate_index << 23;
    if !stereo {
        flags |= MONO_FLAG;
    }
    if joint {
        flags |= JOINT_STEREO;
    }
    block_bytes(first, total, samples as u32, flags, crc, &data)
}

/// En-tête de 32 octets suivi des sous-blocs.
pub(crate) fn block_bytes(first: u64, total: u64, samples: u32, flags: u32, crc: u32, data: &[u8]) -> Vec<u8> {
    let mut block = b"wvpk".to_vec();
    block.extend(((data.len() + 24) as u32).to_le_bytes());
    block.extend(0x410u16.to_le_bytes());
    block.push((first >> 32) as u8);
    block.push(0);
    block.extend((total as u32).to_le_bytes());
    block.extend((first as u32).to_le_bytes());
    block.extend(samples.to_le_bytes());
    block.extend(flags.to_le_bytes());
    block.extend(crc.to_le_bytes());
    block.extend_from_slice(data);
    block
}

/// Fichier complet : canaux groupés par blocs stéréo puis mono (comme l'encodeur de
/// référence), `ID_CHANNEL_INFO` au-delà de deux canaux.
pub(crate) fn encode_wavpack(options: &TestWavPack, planes: &[Vec<i32>]) -> Vec<u8> {
    let total = planes[0].len();
    let mut file = Vec::new();
    let mut first = 0;
    while first < total {
        let count = options.block_samples.min(total - first);
        let mut groups: Vec<Vec<&[i32]>> = Vec::new();
        let mut channel = 0;
        while channel < planes.len() {
            let width = if planes.len() - channel >= 2 { 2 } else { 1 };
            groups.push((channel..channel + width).map(|index| &planes[index][first..first + count]).collect());
            channel += width;
        }
        for (index, group) in groups.iter().enumerate() {
            let mut position = 0;
            if index == 0 {
                position |= INITIAL_BLOCK;
            }
            if index + 1 == groups.len() {
                position |= FINAL_BLOCK;
            }
            // Nombre de canaux et masque WAVE usuel (FFmpeg exige le masque).
            let mask = match planes.len() {
                3 => 0x07,
                4 => 0x33,
                5 => 0x37,
                6 => 0x3F,
                _ => 0,
            };
            let extra = if index == 0 && planes.len() > 2 { sub_block(0x0D, &[planes.len() as u8, mask]) } else { Vec::new() };
            file.extend(encode_block(options, group, first as u64, total as u64, position, &extra));
        }
        first += count;
    }
    file
}

/// Signal pseudo-aléatoire filtré (bruit coloré) de `bits` bits, avec des passages à zéro.
pub(crate) fn test_signal(len: usize, bits: u32, seed: u64) -> Vec<i32> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    let max = (1i64 << (bits - 1)) - 1;
    let mut smooth = 0i64;
    (0..len)
        .map(|index| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let noise = ((state >> 33) as i64 & 0xFFFF) - 0x8000;
            smooth = (smooth * 7 + noise * (max >> 15).max(1)) / 8;
            // Silences intercalés : exercent les suites de zéros.
            if (index / 700) % 5 == 4 { 0 } else { smooth.clamp(-max - 1, max) as i32 }
        })
        .collect()
}
