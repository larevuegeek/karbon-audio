//! Décisions de la sortie CoreAudio exclusive, sans aucun appel système : fréquences
//! déclarées, choix du format physique, verdict bit-perfect. Compilé partout pour que les
//! tests tournent aussi sous Windows et Linux ; seul `coreaudio_output` (macOS) s'en sert.

use crate::decoder::SampleFormat;

pub const FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
pub const FLAG_IS_FLOAT: u32 = 1;
pub const FLAG_IS_SIGNED_INTEGER: u32 = 4;
pub const FLAG_IS_PACKED: u32 = 8;
/// Format réservé à un seul client (mode « entier ») : le HAL ne nous donnerait plus de flottants.
pub const FLAG_IS_NON_MIXABLE: u32 = 64;

/// Tolérance sur les fréquences : les DAC déclarent des bornes en flottant, pas toujours entières.
const RATE_TOLERANCE: f64 = 0.5;

/// Même disposition mémoire que `AudioStreamBasicDescription` (CoreAudioTypes.h).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StreamDescription {
    pub sample_rate: f64,
    pub format_id: u32,
    pub format_flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
    pub reserved: u32,
}

impl StreamDescription {
    pub fn is_linear_pcm(&self) -> bool {
        self.format_id == FORMAT_LINEAR_PCM
    }

    /// PCM entier (signé), seul cas où la conversion flottant → entier du HAL est exacte.
    pub fn is_integer(&self) -> bool {
        self.is_linear_pcm() && self.format_flags & FLAG_IS_FLOAT == 0
    }

    /// Flottant 32 bits : le format que l'IOProc doit recevoir.
    pub fn is_float32(&self) -> bool {
        self.is_linear_pcm() && self.format_flags & FLAG_IS_FLOAT != 0 && self.bits_per_channel == 32
    }

    pub fn has_rate(&self, rate: u32) -> bool {
        same_rate(self.sample_rate, rate)
    }

    /// « 24 bits entier à 96000 Hz, 2 canaux ».
    pub fn describe(&self) -> String {
        let kind = if self.is_integer() { "entier" } else if self.is_linear_pcm() { "flottant" } else { "non PCM" };
        format!(
            "{} bits {kind} à {:.0} Hz, {} canaux",
            self.bits_per_channel, self.sample_rate, self.channels_per_frame
        )
    }
}

/// Format physique proposé par un flux, avec la plage de fréquences où il est valable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangedFormat {
    pub format: StreamDescription,
    pub rate_min: f64,
    pub rate_max: f64,
}

/// Fréquence relue (flottante) égale à la fréquence voulue.
pub fn same_rate(actual: f64, rate: u32) -> bool {
    (actual - f64::from(rate)).abs() < RATE_TOLERANCE
}

/// Le périphérique déclare-t-il exactement `rate` parmi ses fréquences nominales ?
/// `ranges` : `kAudioDevicePropertyAvailableNominalSampleRates` (bornes discrètes ou plages).
pub fn rate_declared(ranges: &[(f64, f64)], rate: u32) -> bool {
    let rate = f64::from(rate);
    ranges.iter().any(|&(min, max)| rate >= min - RATE_TOLERANCE && rate <= max + RATE_TOLERANCE)
}

/// Fréquences déclarées, lisibles : « 44100, 48000, 88200–96000 ».
pub fn describe_rates(ranges: &[(f64, f64)]) -> String {
    if ranges.is_empty() {
        return "aucune".into();
    }
    ranges
        .iter()
        .map(|&(min, max)| {
            if (max - min).abs() < RATE_TOLERANCE { format!("{min:.0}") } else { format!("{min:.0}–{max:.0}") }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Profondeur à préserver : bits entiers de la source, 24 pour un mot DoP, 32 pour du flottant.
pub fn source_bits(format: SampleFormat) -> u32 {
    match format {
        SampleFormat::Int { bits } => u32::from(bits),
        SampleFormat::Dsd => 24,
        SampleFormat::Float => 32,
    }
}

/// Choisit le format physique à régler sur le flux, parmi ceux qu'il annonce. Renvoie le
/// descripteur prêt à écrire (fréquence fixée), ou `None` si aucun ne convient.
///
/// Conditions : PCM linéaire mixable (le HAL nous donne alors du Float32), même fréquence,
/// même nombre de canaux. Préférence : entier d'au moins 24 bits et d'au moins la profondeur
/// source, le moins de bits possible (24 avant 32), le format courant à égalité. En DoP, seul
/// un entier d'au moins 24 bits convient (sinon les marqueurs seraient tronqués). En PCM, une
/// profondeur moindre puis un format flottant (haut-parleurs du Mac) restent des derniers
/// recours, non bit-perfect.
pub fn choose_physical_format(
    available: &[RangedFormat],
    current: Option<&StreamDescription>,
    rate: u32,
    channels: u16,
    source_bits: u32,
    dop: bool,
) -> Option<StreamDescription> {
    let wanted = f64::from(rate);
    let tier = |format: &StreamDescription| -> u8 {
        let bits = format.bits_per_channel;
        if !format.is_integer() {
            3
        } else if bits >= 24 && bits >= source_bits {
            0
        } else if bits >= source_bits {
            1
        } else {
            2
        }
    };
    available
        .iter()
        .filter(|ranged| {
            let format = &ranged.format;
            (format.is_integer() || (format.is_linear_pcm() && !dop))
                && format.format_flags & FLAG_IS_NON_MIXABLE == 0
                && format.channels_per_frame == u32::from(channels)
                && wanted >= ranged.rate_min - RATE_TOLERANCE
                && wanted <= ranged.rate_max + RATE_TOLERANCE
                && (!dop || format.bits_per_channel >= 24)
        })
        .map(|ranged| StreamDescription { sample_rate: wanted, ..ranged.format })
        .min_by_key(|format| {
            let bits = format.bits_per_channel;
            // Plus de bits n'apporte rien au-delà du nécessaire ; à défaut, le plus large.
            let closeness = if tier(format) >= 2 { u32::MAX - bits } else { bits };
            let not_current = current.is_none_or(|current| !same_layout(current, format));
            (tier(format), closeness, not_current)
        })
}

/// Un format physique stéréo, mixable, couvre `rate` avec ce conteneur : entier de
/// `valid_bits` sur `bytes` octets, ou Float32. Sert au sondage des capacités.
pub fn physical_accepts(available: &[RangedFormat], rate: u32, bytes: u32, valid_bits: u32, float: bool) -> bool {
    let wanted = f64::from(rate);
    available.iter().any(|ranged| {
        let format = &ranged.format;
        let width = format.bytes_per_frame / format.channels_per_frame.max(1);
        let sample = if float {
            format.is_float32()
        } else {
            format.is_integer() && format.bits_per_channel == valid_bits && width == bytes
        };
        sample
            && format.format_flags & FLAG_IS_NON_MIXABLE == 0
            && format.channels_per_frame == 2
            && wanted >= ranged.rate_min - RATE_TOLERANCE
            && wanted <= ranged.rate_max + RATE_TOLERANCE
    })
}

/// Même codage d'échantillon (on ignore la fréquence, réglée à part).
pub fn same_layout(a: &StreamDescription, b: &StreamDescription) -> bool {
    a.format_id == b.format_id
        && a.format_flags == b.format_flags
        && a.bytes_per_frame == b.bytes_per_frame
        && a.channels_per_frame == b.channels_per_frame
        && a.bits_per_channel == b.bits_per_channel
}

/// Ce que l'on sait du chemin réellement établi.
#[derive(Debug, Clone, Copy)]
pub struct ExclusiveCheck<'a> {
    pub source: SampleFormat,
    /// Hog mode détenu par notre processus.
    pub hog: bool,
    /// Fréquence nominale relue après démarrage = fréquence voulue.
    pub rate_confirmed: bool,
    /// Format physique relu après démarrage.
    pub physical: Option<&'a StreamDescription>,
}

/// Bit-perfect : hog mode, fréquence confirmée, format physique entier d'au moins la
/// profondeur source, source d'au plus 24 bits (la mantisse d'un f32 du HAL). `Err` dit pourquoi.
pub fn bit_perfect_verdict(check: &ExclusiveCheck<'_>) -> Result<(), String> {
    if !check.hog {
        return Err("sans hog mode, une autre application peut être mixée".into());
    }
    if !check.rate_confirmed {
        return Err("fréquence du périphérique non confirmée".into());
    }
    let Some(physical) = check.physical else {
        return Err("format physique illisible".into());
    };
    if !physical.is_integer() {
        return Err(format!("format physique {}", physical.describe()));
    }
    let bits = source_bits(check.source);
    match check.source {
        SampleFormat::Float => {
            return Err("source flottante : CoreAudio la quantifie vers l'entier du DAC".into());
        }
        SampleFormat::Int { .. } if bits > 24 => {
            return Err(format!(
                "source {bits} bits entiers : le Float32 du HAL n'en transporte que 24"
            ));
        }
        _ => {}
    }
    if physical.bits_per_channel < bits {
        return Err(format!("format physique {} bits < source {bits} bits", physical.bits_per_channel));
    }
    Ok(())
}

#[cfg(test)]
#[path = "coreaudio_plan_tests.rs"]
mod tests;
