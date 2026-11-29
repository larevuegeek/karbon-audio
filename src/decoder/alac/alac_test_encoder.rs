//! Encodeur ALAC minimal, réservé aux tests : il reproduit pas à pas l'état du décodeur
//! (prédiction adaptative, moyenne du codage de Rice) pour écrire des paquets valides qui
//! couvrent chaque chemin : éléments SCE/CPE/LFE, mixage, octets décalés, trames en clair,
//! trames partielles, modes et ordres de prédiction, éléments DSE et FIL.

/// Paramètres du flux (cookie).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TestStream {
    pub frame_length: u32,
    pub bit_depth: u8,
    pub channels: u8,
    pub sample_rate: u32,
    pub kb: u8,
    pub mb: u8,
    pub pb: u8,
}

impl TestStream {
    pub(crate) fn new(bit_depth: u8, channels: u8, frame_length: u32) -> Self {
        Self {
            frame_length,
            bit_depth,
            channels,
            sample_rate: 44_100,
            kb: 14,
            mb: 10,
            pb: 40,
        }
    }

    /// ALACSpecificConfig (24 octets).
    pub(crate) fn cookie(&self) -> Vec<u8> {
        let mut bytes = self.frame_length.to_be_bytes().to_vec();
        bytes.extend_from_slice(&[0, self.bit_depth, self.pb, self.mb, self.kb, self.channels]);
        bytes.extend_from_slice(&255u16.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&self.sample_rate.to_be_bytes());
        bytes
    }
}

/// Choix d'encodage d'un paquet.
#[derive(Debug, Clone)]
pub(crate) struct TestPacket {
    pub escape: bool,
    pub shift_bytes: u32,
    pub mode: u32,
    pub order: usize,
    pub den_shift: u32,
    pub mix_bits: u32,
    pub mix_weight: i32,
    /// Insère un élément DSE et un FIL avant les canaux.
    pub extra_elements: bool,
    /// Écrit toujours le nombre d'échantillons (trame partielle).
    pub partial: bool,
}

impl Default for TestPacket {
    fn default() -> Self {
        Self {
            escape: false,
            shift_bytes: 0,
            mode: 0,
            order: 4,
            den_shift: 9,
            mix_bits: 2,
            mix_weight: 2,
            extra_elements: false,
            partial: false,
        }
    }
}

struct BitWriter {
    bytes: Vec<u8>,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bits: 0,
        }
    }

    fn write(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            let set = (value >> bit) & 1;
            *self.bytes.last_mut().unwrap() |= (set as u8) << (7 - self.bits % 8);
            self.bits += 1;
        }
    }

    fn align(&mut self) {
        while self.bits % 8 != 0 {
            self.write(0, 1);
        }
    }
}

fn sign_extend(value: i32, bits: u32) -> i32 {
    let unused = 32 - bits;
    (value << unused) >> unused
}

fn zigzag(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

/// Écrit une valeur de Rice telle que la lit le décodeur.
fn write_rice(writer: &mut BitWriter, value: u32, k: u32, escape_bits: u32) {
    let escape = |writer: &mut BitWriter| {
        writer.write(0x1FF, 9);
        writer.write(value, escape_bits);
    };
    match k {
        0 if value == 0 => writer.write(0, 1),
        0 => escape(writer),
        1 if value < 9 => {
            writer.write((1 << value) - 1, value);
            writer.write(0, 1);
        }
        1 => escape(writer),
        _ => {
            let modulus = (1u32 << k) - 1;
            let quotient = value / modulus;
            let remainder = value % modulus;
            if quotient >= 9 {
                return escape(writer);
            }
            writer.write((1 << quotient) - 1, quotient);
            writer.write(0, 1);
            if remainder == 0 {
                writer.write(0, k - 1);
            } else {
                writer.write(remainder + 1, k);
            }
        }
    }
}

fn log2_mean(mean: u32) -> u32 {
    31 - ((mean >> 9) + 3).leading_zeros()
}

/// Codage de Rice adaptatif des résidus, en miroir de `decode_residuals`.
fn write_residuals(
    writer: &mut BitWriter,
    residuals: &[i32],
    stream: &TestStream,
    factor: u32,
    bits: u32,
) {
    let mut mean = u32::from(stream.mb);
    let k_limit = u32::from(stream.kb);
    let mut toggle = 0u32;
    let mut index = 0;
    while index < residuals.len() {
        let value = zigzag(residuals[index]);
        assert!(value >= toggle, "valeur nulle après une plage de zéros");
        let k = log2_mean(mean).min(k_limit);
        write_rice(writer, value - toggle, k, bits);
        index += 1;
        toggle = 0;
        if value > 0xFFFF {
            mean = 0xFFFF;
        } else {
            mean = mean
                .wrapping_add(factor * value)
                .wrapping_sub(factor.wrapping_mul(mean) >> 9);
        }
        if mean < 128 && index < residuals.len() {
            let zeros = residuals[index..]
                .iter()
                .take_while(|&&value| value == 0)
                .count()
                .min(0xFFFF);
            let k = (mean.leading_zeros() - 24 + ((mean + 16) >> 6)).min(k_limit);
            write_rice(writer, zeros as u32, k, 16);
            if zeros < 0xFFFF {
                toggle = 1;
            }
            index += zeros;
            mean = 0;
        }
    }
}

/// Coefficients de départ d'un ordre donné (quelconques : l'adaptation les corrige).
fn initial_coefs(order: usize, den_shift: u32) -> Vec<i16> {
    (0..order)
        .map(|k| {
            let base = (1i32 << den_shift).min(2048);
            ((base * if k % 2 == 0 { 3 } else { -1 }) / (k as i32 + 2)) as i16
        })
        .collect()
}

/// Résidus produisant `target` après la prédiction du décodeur (même arithmétique).
fn predict_residuals(target: &[i32], coefs: &[i16], den_shift: u32, bits: u32) -> Vec<i32> {
    let order = coefs.len();
    let len = target.len();
    let mut residuals = vec![0; len];
    if len == 0 {
        return residuals;
    }
    residuals[0] = target[0];
    if order == 0 {
        residuals.copy_from_slice(target);
        return residuals;
    }
    if order == 31 {
        for index in 1..len {
            residuals[index] = sign_extend(target[index].wrapping_sub(target[index - 1]), bits);
        }
        return residuals;
    }
    for index in 1..len.min(order + 1) {
        residuals[index] = sign_extend(target[index].wrapping_sub(target[index - 1]), bits);
    }
    let mut coefs: Vec<i32> = coefs.iter().map(|&coef| i32::from(coef)).collect();
    let rounding = (1i32 << den_shift) >> 1;
    for index in order + 1..len {
        let top = target[index - order - 1];
        let mut sum = 0i32;
        for k in 0..order {
            sum = sum.wrapping_add(coefs[k].wrapping_mul(target[index - 1 - k].wrapping_sub(top)));
        }
        let predicted = top.wrapping_add(sum.wrapping_add(rounding) >> den_shift);
        let residual = sign_extend(target[index].wrapping_sub(predicted), bits);
        residuals[index] = residual;
        let mut remaining = residual;
        for k in (0..order).rev() {
            if remaining == 0 {
                break;
            }
            let delta = top.wrapping_sub(target[index - 1 - k]);
            let sign = delta.signum();
            let weight = (order - k) as i32;
            if remaining > 0 {
                coefs[k] = i32::from((coefs[k] - sign) as i16);
                remaining = remaining
                    .wrapping_sub(weight.wrapping_mul(sign.wrapping_mul(delta) >> den_shift));
                if remaining <= 0 {
                    break;
                }
            } else {
                coefs[k] = i32::from((coefs[k] + sign) as i16);
                remaining = remaining.wrapping_sub(
                    weight.wrapping_mul(sign.wrapping_neg().wrapping_mul(delta) >> den_shift),
                );
                if remaining >= 0 {
                    break;
                }
            }
        }
    }
    residuals
}

/// Résidus d'un canal codé, selon le mode (15 : intégration préalable par le décodeur).
fn channel_residuals(target: &[i32], options: &TestPacket, bits: u32) -> (Vec<i16>, Vec<i32>) {
    let coefs = if options.order == 31 {
        vec![0; 31]
    } else {
        initial_coefs(options.order, options.den_shift)
    };
    let fir = predict_residuals(target, &coefs, options.den_shift, bits);
    if options.mode == 0 {
        return (coefs, fir);
    }
    let mut residuals = fir.clone();
    for index in 1..fir.len() {
        residuals[index] = sign_extend(fir[index].wrapping_sub(fir[index - 1]), bits);
    }
    (coefs, residuals)
}

fn write_element(
    writer: &mut BitWriter,
    stream: &TestStream,
    options: &TestPacket,
    tag: u32,
    channels: &[&[i32]],
) {
    let count = channels[0].len();
    let bit_depth = u32::from(stream.bit_depth);
    let partial = options.partial || count != stream.frame_length as usize;
    writer.write(tag, 3);
    writer.write(0, 4);
    writer.write(0, 12);
    writer.write(u32::from(partial), 1);
    let shift_bytes = if options.escape {
        0
    } else {
        options.shift_bytes
    };
    writer.write(shift_bytes, 2);
    writer.write(u32::from(options.escape), 1);
    if partial {
        writer.write(count as u32, 32);
    }
    if options.escape {
        for index in 0..count {
            for channel in channels {
                writer.write(
                    channel[index] as u32 & (u32::MAX >> (32 - bit_depth)),
                    bit_depth,
                );
            }
        }
        return;
    }
    let shift = 8 * shift_bytes;
    let pair = channels.len() == 2;
    let bits = bit_depth - shift + u32::from(pair);
    // Séparation des octets de poids faible, puis mixage d'une paire.
    let high: Vec<Vec<i32>> = channels
        .iter()
        .map(|channel| channel.iter().map(|&sample| sample >> shift).collect())
        .collect();
    let (mix_bits, mix_weight) = if pair {
        (options.mix_bits, options.mix_weight)
    } else {
        (0, 0)
    };
    let coded: Vec<Vec<i32>> = if pair && mix_weight != 0 {
        let side: Vec<i32> = high[0].iter().zip(&high[1]).map(|(&l, &r)| l - r).collect();
        let mid = high[1]
            .iter()
            .zip(&side)
            .map(|(&r, &v)| r + ((mix_weight * v) >> mix_bits))
            .collect();
        vec![mid, side]
    } else {
        high
    };
    writer.write(mix_bits, 8);
    writer.write(mix_weight as u32 & 0xFF, 8);
    let encoded: Vec<(Vec<i16>, Vec<i32>)> = coded
        .iter()
        .map(|channel| channel_residuals(channel, options, bits))
        .collect();
    for (coefs, _) in &encoded {
        writer.write(options.mode, 4);
        writer.write(options.den_shift, 4);
        writer.write(4, 3);
        writer.write(coefs.len() as u32, 5);
        for &coef in coefs {
            writer.write(coef as u16 as u32, 16);
        }
    }
    if shift > 0 {
        for index in 0..count {
            for channel in channels {
                writer.write(channel[index] as u32 & ((1 << shift) - 1), shift);
            }
        }
    }
    for (_, residuals) in &encoded {
        write_residuals(writer, residuals, stream, u32::from(stream.pb), bits);
    }
}

/// Encode un paquet ; `planes` est dans l'ordre des canaux ALAC (C L R … pour 3 canaux et plus).
pub(crate) fn encode_packet(
    stream: &TestStream,
    options: &TestPacket,
    planes: &[&[i32]],
) -> Vec<u8> {
    assert_eq!(planes.len(), usize::from(stream.channels));
    let mut writer = BitWriter::new();
    if options.extra_elements {
        // DSE aligné de 3 octets, puis FIL de 17 octets (forme longue).
        writer.write(4, 3);
        writer.write(0, 4);
        writer.write(1, 1);
        writer.write(3, 8);
        writer.align();
        writer.write(0xABCDEF, 24);
        writer.write(6, 3);
        writer.write(15, 4);
        writer.write(3, 8);
        for _ in 0..17 {
            writer.write(0x55, 8);
        }
    }
    // Disposition des éléments d'Apple selon le nombre de canaux (LFE en dernier).
    let layout: &[(u32, usize)] = match stream.channels {
        1 => &[(0, 1)],
        2 => &[(1, 2)],
        3 => &[(0, 1), (1, 2)],
        4 => &[(0, 1), (1, 2), (0, 1)],
        5 => &[(0, 1), (1, 2), (1, 2)],
        6 => &[(0, 1), (1, 2), (1, 2), (3, 1)],
        7 => &[(0, 1), (1, 2), (1, 2), (0, 1), (3, 1)],
        _ => &[(0, 1), (1, 2), (1, 2), (1, 2), (3, 1)],
    };
    let mut next = 0;
    for &(tag, count) in layout {
        write_element(
            &mut writer,
            stream,
            options,
            tag,
            &planes[next..next + count],
        );
        next += count;
    }
    writer.write(7, 3);
    writer.align();
    writer.bytes
}

/// Générateur pseudo-aléatoire déterministe (xorshift).
pub(crate) struct TestRandom(pub u64);

impl TestRandom {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Signal de test sur `bits` bits : sinusoïdes, bruit, silences et valeurs extrêmes.
pub(crate) fn test_signal(len: usize, bits: u8, seed: u64) -> Vec<i32> {
    let mut random = TestRandom(seed | 1);
    let max = ((1i64 << (bits - 1)) - 1) as f64;
    (0..len)
        .map(|index| {
            let phase = (index as u64 + seed * 977) % 9000;
            let value = match phase {
                0..=399 => 0.0, // silence : plages de zéros
                400..=449 => {
                    if index % 2 == 0 {
                        max
                    } else {
                        -max - 1.0
                    }
                }
                _ => {
                    let time = index as f64 / 44_100.0;
                    let tone =
                        (time * (220.0 + seed as f64 * 37.0) * std::f64::consts::TAU).sin() * 0.6;
                    let noise = (random.next() % 2001) as f64 / 1000.0 - 1.0;
                    (tone + noise * 0.05) * max
                }
            };
            value.round().clamp(-max - 1.0, max) as i32
        })
        .collect()
}
