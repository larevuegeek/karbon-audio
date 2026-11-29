//! Décodeur d'intervalle des versions ≥ 3.90 et valeurs résiduelles qu'il transporte :
//! un symbole de « dépassement » (modèle de fréquences fixe), puis un reste borné par un
//! pivot qui suit la moyenne glissante des valeurs (paramètre adaptatif `k`).
//! Décodeur d'intervalle à la Subbotin sur 32 bits : 7 bits d'avance au démarrage,
//! renormalisation octet par octet sous 2^23. Les tables de fréquences cumulées sont celles du
//! format Monkey's Audio (modèles « 3.97 » et « 3.98 »), recoupées sur les fichiers de test.

/// Renormalisation dès que l'intervalle descend sous 2^23.
const BOTTOM_VALUE: u32 = 1 << 23;
/// Symbole d'échappement : valeur codée en clair.
const ESCAPE_SYMBOL: u32 = 63;
/// Au-delà, les symboles ont tous une fréquence de 1 sur 65 536.
const TAIL_START: u32 = 65492;
/// Octets lus au-delà de la trame sans erreur : en fin de trame, le décodeur anticipe
/// quelques octets que l'encodeur n'a pas écrits (lus comme des zéros).
pub(super) const OVERRUN_MARGIN: usize = 16;

/// Fréquences cumulées des 21 premiers symboles, versions 3.90 à 3.98.
pub(super) const COUNTS_3970: [u32; 22] = [
    0, 14824, 28224, 39348, 47855, 53994, 58171, 60926, 62682, 63786, 64463, 64878, 65126, 65276,
    65365, 65419, 65450, 65469, 65480, 65487, 65491, 65493,
];
/// Fréquences cumulées, versions ≥ 3.99.
pub(super) const COUNTS_3980: [u32; 22] = [
    0, 19578, 36160, 48417, 56323, 60899, 63265, 64435, 64971, 65232, 65351, 65416, 65447, 65466,
    65476, 65482, 65485, 65488, 65490, 65491, 65492, 65493,
];

/// Paramètre de Rice adaptatif d'un canal.
#[derive(Debug, Clone, Copy)]
pub(super) struct ApeRice {
    pub k: u32,
    pub sum: u32,
}

impl ApeRice {
    pub(super) const fn new() -> Self {
        Self { k: 10, sum: 1 << 14 }
    }

    /// Suit la moyenne des valeurs : `sum` ≈ 16 × moyenne, `k` ≈ log2(moyenne).
    #[inline(always)]
    pub(super) fn update(&mut self, value: u32) {
        self.sum = self
            .sum
            .wrapping_add(value.wrapping_add(1) / 2)
            .wrapping_sub(self.sum.wrapping_add(16) >> 5);
        let low = if self.k == 0 { 0 } else { 1 << (self.k + 4) };
        if self.sum < low {
            self.k -= 1;
        } else if self.sum >= 1 << (self.k + 5) && self.k < 24 {
            self.k += 1;
        }
    }
}

/// Repli d'un entier non signé en entier signé : 0, 1, -1, 2, -2…
#[inline(always)]
fn to_signed(value: u32) -> i32 {
    // Sans branchement : impair → (v >> 1) + 1, pair → -(v >> 1).
    (((value >> 1) ^ (value & 1).wrapping_sub(1)) as i32).wrapping_add(1)
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct ApeRangeDecoder {
    low: u32,
    range: u32,
    help: u32,
    buffer: u32,
    /// Prochain octet à lire dans la trame.
    pub position: usize,
    /// Lecture au-delà des données de la trame.
    pub overrun: bool,
    /// Valeur hors des bornes du format.
    pub invalid: bool,
    /// Octets tolérés au-delà des données (aucun si la trame est coupée par la fin du fichier).
    pub margin: usize,
}

impl ApeRangeDecoder {
    #[inline(always)]
    fn next_byte(&mut self, data: &[u8]) -> u32 {
        match data.get(self.position) {
            Some(&byte) => {
                self.position += 1;
                u32::from(byte)
            }
            None => {
                self.position += 1;
                if self.position > data.len() + self.margin {
                    self.overrun = true;
                }
                0
            }
        }
    }

    /// Démarre le décodage à `position` (le premier octet de la trame est ignoré par l'appelant).
    pub(super) fn start(&mut self, data: &[u8], position: usize) {
        self.position = position;
        self.buffer = self.next_byte(data);
        self.low = self.buffer >> 1;
        self.range = 1 << 7;
    }

    /// Redémarre un octet en arrière (fin du canal Y, versions 3.90 à 3.92).
    pub(super) fn restart(&mut self, data: &[u8]) {
        self.normalize(data);
        let position = self.position.saturating_sub(1);
        self.start(data, position);
    }

    #[inline(always)]
    fn normalize(&mut self, data: &[u8]) {
        while self.range <= BOTTOM_VALUE {
            self.buffer = (self.buffer << 8) | self.next_byte(data);
            self.low = (self.low << 8) | ((self.buffer >> 1) & 0xFF);
            self.range <<= 8;
        }
    }

    #[inline(always)]
    fn decode_frequency(&mut self, data: &[u8], total: u32) -> u32 {
        self.normalize(data);
        self.help = self.range / total;
        self.low / self.help
    }

    #[inline(always)]
    fn decode_shift(&mut self, data: &[u8], shift: u32) -> u32 {
        self.normalize(data);
        self.help = self.range >> shift;
        self.low / self.help
    }

    #[inline(always)]
    fn update(&mut self, width: u32, start: u32) {
        self.low = self.low.wrapping_sub(self.help.wrapping_mul(start));
        self.range = self.help.wrapping_mul(width);
    }

    /// `count` bits en clair (au plus 23 pour garder un pas non nul).
    #[inline(always)]
    fn decode_bits(&mut self, data: &[u8], count: u32) -> u32 {
        let value = self.decode_shift(data, count);
        self.update(1, value);
        value
    }

    /// Symbole de dépassement selon le modèle `counts`.
    #[inline(always)]
    fn decode_symbol(&mut self, data: &[u8], counts: &[u32; 22]) -> u32 {
        // Comparaisons à `help × seuil` plutôt qu'une division : `help × 65 536` tient sur 32 bits.
        self.normalize(data);
        let help = self.range >> 16;
        self.help = help;
        if self.low >= help * (TAIL_START + 1) {
            let frequency = self.low / help;
            if frequency > 65535 {
                self.invalid = true;
            }
            self.update(1, frequency);
            return frequency - 65472;
        }
        let mut symbol = 0;
        while help * counts[symbol + 1] <= self.low {
            symbol += 1;
        }
        self.update(counts[symbol + 1] - counts[symbol], counts[symbol]);
        symbol as u32
    }

    /// Valeur résiduelle, versions 3.90 à 3.98.
    #[inline(always)]
    pub(super) fn decode_value_3900(&mut self, data: &[u8], rice: &mut ApeRice, version: u16) -> i32 {
        let mut overflow = self.decode_symbol(data, &COUNTS_3970);
        let bits = if overflow == ESCAPE_SYMBOL {
            overflow = 0;
            self.decode_bits(data, 5)
        } else {
            rice.k.saturating_sub(1)
        };
        let mut value = if bits <= 16 || version < 3910 {
            if bits > 23 {
                self.invalid = true;
                return 0;
            }
            self.decode_bits(data, bits)
        } else {
            let low = self.decode_bits(data, 16);
            low | (self.decode_bits(data, bits - 16) << 16)
        };
        value = value.wrapping_add(overflow.wrapping_shl(bits));
        rice.update(value);
        to_signed(value)
    }

    /// Valeur résiduelle, versions ≥ 3.99 : reste borné par le pivot `sum / 32`.
    #[inline(always)]
    pub(super) fn decode_value_3990(&mut self, data: &[u8], rice: &mut ApeRice) -> i32 {
        let pivot = (rice.sum >> 5).max(1);
        let mut overflow = self.decode_symbol(data, &COUNTS_3980);
        if overflow == ESCAPE_SYMBOL {
            overflow = self.decode_bits(data, 16) << 16;
            overflow |= self.decode_bits(data, 16);
        }
        let base = if pivot < 1 << 16 {
            let base = self.decode_frequency(data, pivot);
            self.update(1, base);
            base
        } else {
            // Pivot sur plus de 16 bits : partie haute puis `shift` bits bas.
            let shift = 32 - (pivot >> 16).leading_zeros();
            let high = self.decode_frequency(data, (pivot >> shift) + 1);
            self.update(1, high);
            let low = self.decode_frequency(data, 1 << shift);
            self.update(1, low);
            (high << shift).wrapping_add(low)
        };
        let value = base.wrapping_add(overflow.wrapping_mul(pivot));
        rice.update(value);
        to_signed(value)
    }
}
