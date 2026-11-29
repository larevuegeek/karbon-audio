//! Flux DTS-HD Master Audio synthétiques pour les tests : sous-flux d'extension portant un
//! XLL sans Core (codes linéaires, prédiction fixe, décorrélation d'une paire), rangés dans
//! un conteneur DTS-HD. Le décodage doit rendre exactement les échantillons codés. Les CRC
//! des en-têtes sont calculés (`seal_crc`).

use super::dts_crc::crc16;

/// Écriture de bits MSB-first.
#[derive(Default)]
pub(super) struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    pub(super) fn put(&mut self, value: u64, count: u32) {
        for bit in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if (value >> bit) & 1 == 1 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
    }

    pub(super) fn align(&mut self) {
        self.bits = self.bytes.len() * 8;
    }

    /// Bourrage nul jusqu'à `bytes` octets.
    pub(super) fn pad_to(&mut self, bytes: usize) {
        self.align();
        self.bytes.resize(bytes, 0);
        self.bits = bytes * 8;
    }

    pub(super) fn len(&self) -> usize {
        self.bits.div_ceil(8)
    }

    /// Bits écrits.
    pub(super) fn position(&self) -> usize {
        self.bits
    }

    pub(super) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Paramètres du flux XLL synthétique.
#[derive(Debug, Clone, Copy)]
pub(super) struct XllSpec {
    pub bits: u32,
    /// Ordre de prédiction fixe de chaque canal (deux canaux).
    pub fixed_order: [u8; 2],
    /// Coefficient de décorrélation de la paire (0 : sans).
    pub decorrelation: i32,
    pub frames: usize,
}

pub(super) const SEGMENT_SAMPLES: usize = 256;
pub(super) const SEGMENTS: usize = 2;
pub(super) const FRAME_SAMPLES: usize = SEGMENT_SAMPLES * SEGMENTS;

/// Échantillons de test : deux canaux corrélés, dans la résolution demandée.
pub(super) fn test_signal(spec: &XllSpec) -> [Vec<i32>; 2] {
    let total = FRAME_SAMPLES * spec.frames;
    let amplitude = f64::from(1u32 << (spec.bits - 3));
    let left: Vec<i32> = (0..total)
        .map(|n| {
            let t = n as f64;
            (amplitude * (0.6 * (t * 0.031).sin() + 0.3 * (t * 0.173).sin())) as i32
                + (n % 7) as i32
        })
        .collect();
    let right = left
        .iter()
        .enumerate()
        .map(|(n, &value)| value / 2 + ((n * 37 % 101) as i32 - 50))
        .collect();
    [left, right]
}

fn fold(value: i32) -> u64 {
    if value >= 0 {
        (value as u64) << 1
    } else {
        ((-(value as i64) as u64) << 1) - 1
    }
}

/// Différences successives `order` fois, conditions initiales nulles dans la trame.
fn residual(samples: &[i32], order: u8) -> Vec<i32> {
    let mut values = samples.to_vec();
    for _ in 0..order {
        for index in (1..values.len()).rev() {
            values[index] -= values[index - 1];
        }
    }
    values
}

/// Une trame XLL (un ensemble de deux canaux L/R, une bande).
pub(super) fn xll_frame(spec: &XllSpec, frame: [&[i32]; 2]) -> Vec<u8> {
    let abits_bits = if spec.bits > 16 { 5 } else { 4 };
    // Décorrélation : le canal 1 est codé moins la contribution du canal 0.
    let coded_right: Vec<i32> = frame[1]
        .iter()
        .zip(frame[0])
        .map(|(&right, &left)| right - ((left * spec.decorrelation + 4) >> 3))
        .collect();
    let residuals = [
        residual(frame[0], spec.fixed_order[0]),
        residual(&coded_right, spec.fixed_order[1]),
    ];
    // Segments : bits d'allocation (valeur + 1 pour les codes linéaires).
    let mut segments = Vec::new();
    for segment in 0..SEGMENTS {
        let mut writer = BitWriter::default();
        if segment > 0 {
            writer.put(0, 1);
        }
        writer.put(0, 1); // paramètres distincts par canal
        writer.put(0, 2); // codes linéaires
        let mut widths = [0u32; 2];
        for (channel, values) in residuals.iter().enumerate() {
            let range = &values[segment * SEGMENT_SAMPLES..(segment + 1) * SEGMENT_SAMPLES];
            let largest = range.iter().map(|&value| fold(value)).max().unwrap_or(0);
            widths[channel] = (64 - largest.leading_zeros()).max(1);
            assert!(widths[channel] <= (1 << abits_bits));
            if segment == 0 {
                writer.put(0, abits_bits); // partie A vide (pas de prédiction adaptative)
            }
            writer.put(u64::from(widths[channel] - 1), abits_bits);
        }
        for (channel, values) in residuals.iter().enumerate() {
            for &value in &values[segment * SEGMENT_SAMPLES..(segment + 1) * SEGMENT_SAMPLES] {
                writer.put(fold(value), widths[channel]);
            }
        }
        writer.align();
        segments.push(writer.into_bytes());
    }
    // En-tête d'ensemble.
    let mut chset = BitWriter::default();
    chset.put(0, 10); // taille, réécrite plus bas
    chset.put(1, 4); // deux canaux
    chset.put(0b11, 2); // canaux d'origine (sans Core)
    chset.put(u64::from(spec.bits - 1), 5);
    chset.put(u64::from(spec.bits - 1), 5);
    chset.put(12, 4); // 48 kHz
    chset.put(0, 2);
    chset.put(0, 2);
    chset.put(1, 1); // primaire
    chset.put(0, 1); // sans coefficients de mixage
    chset.put(1, 1); // hiérarchique
    chset.put(1, 1); // masque de canaux
    chset.put(0b110, 16); // L, R
    let decorrelation = spec.decorrelation != 0;
    chset.put(u64::from(decorrelation), 1);
    if decorrelation {
        chset.put(0, 1); // ordre d'origine : 0, 1
        chset.put(1, 1);
        chset.put(1, 1);
        chset.put(fold(spec.decorrelation), 7);
    }
    chset.put(0, 4);
    chset.put(0, 4);
    chset.put(u64::from(spec.fixed_order[0]), 2);
    chset.put(u64::from(spec.fixed_order[1]), 2);
    chset.align();
    let chset_size = chset.len() + 2;
    let mut chset = chset.into_bytes();
    chset.resize(chset_size, 0);
    patch(&mut chset, 0, (chset_size - 1) as u64, 10);
    seal_crc(&mut chset, 0, chset_size);
    // Table NAVI.
    let mut navi = BitWriter::default();
    for segment in &segments {
        navi.put((segment.len() - 1) as u64, 16);
    }
    navi.align();
    navi.put(0, 16);
    let mut navi = navi.into_bytes();
    let navi_size = navi.len();
    seal_crc(&mut navi, 0, navi_size);
    // En-tête commun.
    let header_size = 16;
    // Taille de trame alignée sur 4 octets, bourrage compris.
    let frame_size =
        (header_size + chset.len() + navi.len() + segments.iter().map(Vec::len).sum::<usize>())
            .div_ceil(4)
            * 4;
    let mut header = BitWriter::default();
    header.put(0x41A2_9547, 32);
    header.put(0, 4);
    header.put((header_size - 1) as u64, 8);
    header.put(15, 5); // taille de trame sur 16 bits
    header.put((frame_size - 1) as u64, 16);
    header.put(0, 4); // un ensemble
    header.put(SEGMENTS.ilog2() as u64, 4);
    header.put(SEGMENT_SAMPLES.ilog2() as u64, 4);
    header.put(15, 5); // tailles NAVI sur 16 bits
    header.put(0, 2);
    header.put(0, 1);
    header.put(15, 5); // masques sur 16 bits
    header.pad_to(header_size);
    let mut bytes = header.into_bytes();
    seal_crc(&mut bytes, 4, header_size);
    bytes.extend(chset);
    bytes.extend(navi);
    for segment in segments {
        bytes.extend(segment);
    }
    // Synchronisation de la trame suivante alignée sur 4 octets.
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
    bytes
}

/// Sous-flux d'extension portant `xll` (actif unique, mode sans perte seul).
pub(super) fn extension_substream(xll: &[u8], bits: u32) -> Vec<u8> {
    let mut writer = BitWriter::default();
    writer.put(0x6458_2025, 32);
    writer.put(0, 8);
    writer.put(0, 2);
    writer.put(0, 1); // en-tête court : tailles sur 8 et 16 bits
    writer.put(0, 8); // taille d'en-tête (bit 43), réécrite
    writer.put(0, 16); // taille du sous-flux (bit 51), réécrite
    writer.put(1, 1); // champs statiques
    writer.put(2, 2);
    writer.put(0, 3);
    writer.put(0, 1);
    writer.put(0, 3); // une présentation
    writer.put(0, 3); // un actif
    writer.put(1, 1);
    writer.put(1, 8);
    writer.put(0, 1); // sans métadonnées de mixage
    writer.put((xll.len() - 1) as u64, 16);
    let descriptor_at = writer.bits;
    writer.put(0, 9); // taille du descripteur, réécrite
    writer.put(0, 3);
    writer.put(0, 3); // ni type, ni langue, ni texte
    writer.put(u64::from(bits - 1), 5);
    writer.put(13, 4);
    writer.put(1, 8); // deux canaux
    writer.put(1, 1); // canaux = haut-parleurs
    writer.put(1, 1); // masque d'activité
    writer.put(3, 2);
    writer.put(0x0002, 16);
    writer.put(0, 3);
    writer.put(0, 2); // ni DRC ni dialogue
    writer.put(1, 2); // XLL seul
    writer.put((xll.len() - 1) as u64, 16);
    writer.put(0, 1);
    writer.put(0, 3);
    while (writer.bits - descriptor_at) % 8 != 0 {
        writer.put(0, 1);
    }
    let descriptor_size = (writer.bits - descriptor_at) / 8;
    writer.put(0, 1); // pas de Core rétrocompatible
    writer.align();
    writer.put(0, 16); // CRC, calculé ensuite
    let header_size = writer.len();
    let mut bytes = writer.into_bytes();
    patch(&mut bytes, 43, (header_size - 1) as u64, 8);
    patch(&mut bytes, 51, (header_size + xll.len() - 1) as u64, 16);
    patch(&mut bytes, descriptor_at, (descriptor_size - 1) as u64, 9);
    seal_exss_crc(&mut bytes);
    bytes.extend_from_slice(xll);
    bytes
}

/// Écrit dans les deux derniers octets de `target[start..end]` le CRC des octets qui les
/// précèdent : le CRC de toute la plage vaut alors 0.
pub(super) fn seal_crc(target: &mut [u8], start: usize, end: usize) {
    let crc = crc16(&target[start..end - 2]);
    target[end - 2..end].copy_from_slice(&crc.to_be_bytes());
}

/// CRC de l'en-tête d'un sous-flux d'extension (de l'octet 5 à la fin de l'en-tête), d'après
/// la taille d'en-tête courte (8 bits au bit 43) ou longue (12 bits, drapeau au bit 42).
pub(super) fn seal_exss_crc(substream: &mut [u8]) {
    let high = usize::from(substream[5] & 0x1F);
    let header_size = if substream[5] & 0x20 != 0 {
        ((high << 7) | usize::from(substream[6] >> 1)) + 1
    } else {
        ((high << 3) | usize::from(substream[6] >> 5)) + 1
    };
    seal_crc(substream, 5, header_size);
}

/// Réécrit `count` bits de `value` à partir du bit `position`.
pub(super) fn patch(target: &mut [u8], position: usize, value: u64, count: u32) {
    for bit in 0..count as usize {
        let one = (value >> (count as usize - 1 - bit)) & 1 == 1;
        let at = position + bit;
        let mask = 0x80 >> (at % 8);
        if one {
            target[at / 8] |= mask;
        } else {
            target[at / 8] &= !mask;
        }
    }
}

/// Flux complet dans un conteneur DTS-HD, et les échantillons qu'il porte.
pub(super) fn dts_hd_file(spec: &XllSpec) -> (Vec<u8>, [Vec<i32>; 2]) {
    let signal = test_signal(spec);
    let mut stream = Vec::new();
    for frame in 0..spec.frames {
        let range = frame * FRAME_SAMPLES..(frame + 1) * FRAME_SAMPLES;
        let xll = xll_frame(spec, [&signal[0][range.clone()], &signal[1][range]]);
        stream.extend(extension_substream(&xll, spec.bits));
    }
    let mut bytes = b"DTSHDHDR".to_vec();
    bytes.extend(16u64.to_be_bytes());
    bytes.extend([0; 16]);
    bytes.extend(b"STRMDATA");
    bytes.extend((stream.len() as u64).to_be_bytes());
    bytes.extend(stream);
    (bytes, signal)
}
