//! AAC sans conteneur : flux ADTS (trames à en-tête de 7 ou 9 octets) ou fichier ADIF
//! (un en-tête `ADIF` puis les blocs bruts à la suite). ISO/IEC 13818-7, 14496-3.

use crate::source::format::{AudioFileFormat, AudioFormatResult};

/// Fréquences indexées par `sampling_frequency_index`.
pub(crate) const AAC_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdtsHeader {
    /// Type d'objet AAC (profil + 1 : 2 = LC).
    pub object_type: u8,
    pub sampling_index: u8,
    pub channel_configuration: u8,
    /// Longueur totale de la trame, en-tête compris.
    pub frame_length: usize,
    /// 7 octets, ou 9 avec le CRC.
    pub header_length: usize,
    /// Blocs bruts dans la trame, moins un.
    pub raw_blocks: u8,
}

impl AdtsHeader {
    #[cfg(test)]
    pub(crate) fn sample_rate(&self) -> u32 {
        AAC_SAMPLE_RATES[usize::from(self.sampling_index)]
    }

    /// AudioSpecificConfig équivalent (2 octets) pour le décodeur AAC.
    pub(crate) fn audio_specific_config(&self) -> [u8; 2] {
        let value = (u16::from(self.object_type) << 11)
            | (u16::from(self.sampling_index) << 7)
            | (u16::from(self.channel_configuration) << 3);
        value.to_be_bytes()
    }

    /// Partie fixe de l'en-tête : identique d'une trame à l'autre dans un flux cohérent.
    fn same_stream(&self, other: &AdtsHeader) -> bool {
        self.object_type == other.object_type
            && self.sampling_index == other.sampling_index
            && self.channel_configuration == other.channel_configuration
    }
}

/// Synchronisation ADTS : 12 bits à 1, puis « layer » 00 (ce qui la distingue de MPEG Audio).
pub(crate) fn has_adts_sync(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] & 0xF6 == 0xF0
}

pub(crate) fn parse_adts_header(bytes: &[u8]) -> Option<AdtsHeader> {
    let bytes = bytes.get(..7)?;
    if !has_adts_sync(bytes) {
        return None;
    }
    let protection_absent = bytes[1] & 0x01 != 0;
    let profile = bytes[2] >> 6;
    let sampling_index = (bytes[2] >> 2) & 0x0F;
    let channel_configuration = ((bytes[2] & 0x01) << 2) | (bytes[3] >> 6);
    let frame_length = (usize::from(bytes[3] & 0x03) << 11) | (usize::from(bytes[4]) << 3) | usize::from(bytes[5] >> 5);
    let header_length = if protection_absent { 7 } else { 9 };
    if sampling_index > 12 || profile == 3 || frame_length <= header_length {
        return None;
    }
    Some(AdtsHeader {
        object_type: profile + 1,
        sampling_index,
        channel_configuration,
        frame_length,
        header_length,
        raw_blocks: bytes[6] & 0x03,
    })
}

/// Trois en-têtes ADTS cohérents aux positions annoncées, depuis le début de `window`.
pub(crate) fn has_adts_sequence(window: &[u8]) -> bool {
    let Some(first) = parse_adts_header(window) else {
        return false;
    };
    let mut position = 0;
    let mut previous = first;
    for _ in 0..2 {
        position += previous.frame_length;
        // Flux très court (une ou deux trames) : la fin exacte du tampon vaut confirmation.
        if position == window.len() {
            return true;
        }
        match window.get(position..).and_then(parse_adts_header) {
            Some(next) if next.same_stream(&first) => previous = next,
            _ => return false,
        }
    }
    true
}

pub(crate) fn detect_raw_aac_format(header: &[u8]) -> AudioFormatResult {
    if header.starts_with(b"ADIF") {
        return AudioFormatResult::Detected(AudioFileFormat::RawAac);
    }
    if parse_adts_header(header).is_some() {
        return AudioFormatResult::Candidate(AudioFileFormat::RawAac);
    }
    AudioFormatResult::Unknown
}

#[cfg(test)]
#[path = "raw_aac_format_detector_tests.rs"]
mod tests;
