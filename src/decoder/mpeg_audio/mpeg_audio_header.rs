//! En-tête de trame MPEG Audio (ISO/IEC 11172-3 § 2.4.2.3, ISO/IEC 13818-3 et l'extension 2.5).
//!
//! Mot de 32 bits : `1111 1111 111v vlly rrrr hhpx mmee coee`
//! (v : version, l : layer, y : absence de CRC, r : débit, h : fréquence, p : remplissage,
//! m : mode, e : extension de mode, c/o : copyright/original, ee : emphase).

/// Longueur de l'en-tête sans le CRC.
pub(crate) const HEADER_LEN: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MpegVersion {
    Mpeg1,
    Mpeg2,
    /// Extension non normalisée de Fraunhofer : fréquences divisées par 4.
    Mpeg25,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChannelMode {
    Stereo,
    JointStereo,
    DualChannel,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameHeader {
    pub(crate) version: MpegVersion,
    /// 1, 2 ou 3.
    pub(crate) layer: u8,
    pub(crate) has_crc: bool,
    /// Débit en bit/s ; le débit libre (indice 0) n'est pas pris en charge.
    pub(crate) bitrate: u32,
    pub(crate) sample_rate: u32,
    /// Indice de fréquence 0 à 8 (44,1 / 48 / 32 kHz, puis MPEG-2, puis MPEG-2.5).
    pub(crate) sample_rate_index: usize,
    pub(crate) mode: ChannelMode,
    pub(crate) mode_extension: u8,
    /// Longueur totale de la trame, en-tête compris.
    pub(crate) frame_len: usize,
}

const BITRATES_V1_L1: [u32; 15] = [
    0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
];
const BITRATES_V1_L2: [u32; 15] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
];
const BITRATES_V1_L3: [u32; 15] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const BITRATES_V2_L1: [u32; 15] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
];
const BITRATES_V2_L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// Les 11 bits de synchronisation sont présents.
#[inline(always)]
pub(crate) fn is_sync_word(word: u32) -> bool {
    word & 0xFFE0_0000 == 0xFFE0_0000
}

/// Contrôle rapide des champs réservés : version 01, layer 00, débit 1111, fréquence 11.
#[inline(always)]
pub(crate) fn has_valid_fields(word: u32) -> bool {
    (word >> 19) & 3 != 1
        && (word >> 17) & 3 != 0
        && (word >> 12) & 0xF != 0xF
        && (word >> 10) & 3 != 3
}

impl FrameHeader {
    /// Interprète un mot d'en-tête ; `None` si la trame est invalide ou en débit libre.
    pub(crate) fn parse(word: u32) -> Option<Self> {
        Self::parse_with(word, None)
    }

    /// Comme `parse`, en acceptant le débit libre si la longueur de base des trames du flux
    /// (en slots, sans remplissage) est connue.
    pub(crate) fn parse_with(word: u32, free_slots: Option<usize>) -> Option<Self> {
        if !is_sync_word(word) || !has_valid_fields(word) {
            return None;
        }
        let version = match (word >> 19) & 3 {
            0 => MpegVersion::Mpeg25,
            2 => MpegVersion::Mpeg2,
            _ => MpegVersion::Mpeg1,
        };
        let layer = 4 - ((word >> 17) & 3) as u8;
        let bitrate_index = ((word >> 12) & 0xF) as usize;
        if bitrate_index == 0 && free_slots.is_none() {
            return None;
        }
        let kbps = match (version, layer) {
            (MpegVersion::Mpeg1, 1) => BITRATES_V1_L1[bitrate_index],
            (MpegVersion::Mpeg1, 2) => BITRATES_V1_L2[bitrate_index],
            (MpegVersion::Mpeg1, _) => BITRATES_V1_L3[bitrate_index],
            (_, 1) => BITRATES_V2_L1[bitrate_index],
            _ => BITRATES_V2_L23[bitrate_index],
        };
        let rate_bits = ((word >> 10) & 3) as usize;
        let sample_rate_index = match version {
            MpegVersion::Mpeg1 => rate_bits,
            MpegVersion::Mpeg2 => 3 + rate_bits,
            MpegVersion::Mpeg25 => 6 + rate_bits,
        };
        let sample_rate = [
            44_100, 48_000, 32_000, 22_050, 24_000, 16_000, 11_025, 12_000, 8_000,
        ][sample_rate_index];
        let mode = match (word >> 6) & 3 {
            0 => ChannelMode::Stereo,
            1 => ChannelMode::JointStereo,
            2 => ChannelMode::DualChannel,
            _ => ChannelMode::Mono,
        };
        let padding = (word >> 9) & 1;
        let slot = if layer == 1 { 4 } else { 1 };
        let samples = match (layer, version) {
            (1, _) => 384,
            (2, _) | (3, MpegVersion::Mpeg1) => 1152,
            _ => 576,
        };
        if bitrate_index == 0 {
            // Débit libre : longueur imposée par le flux, débit équivalent déduit.
            let slots = free_slots? + padding as usize;
            let frame_len = slots * slot;
            let bitrate = (frame_len as u64 * 8 * u64::from(sample_rate) / samples) as u32;
            return Some(Self {
                version,
                layer,
                has_crc: (word >> 16) & 1 == 0,
                bitrate,
                sample_rate,
                sample_rate_index,
                mode,
                mode_extension: ((word >> 4) & 3) as u8,
                frame_len,
            });
        }
        // Couche II : certaines combinaisons débit/mode sont interdites (tableau 3-B.2).
        if layer == 2 {
            let forbidden = if mode == ChannelMode::Mono {
                matches!(kbps, 224 | 256 | 320 | 384)
            } else {
                matches!(kbps, 32 | 48 | 56 | 80)
            };
            if forbidden {
                return None;
            }
        }
        let bitrate = kbps * 1000;
        // Longueur en « slots » : 4 octets pour la couche I, 1 octet sinon.
        let frame_len = match layer {
            1 => (12 * bitrate / sample_rate + padding) * 4,
            3 if version != MpegVersion::Mpeg1 => 72 * bitrate / sample_rate + padding,
            _ => 144 * bitrate / sample_rate + padding,
        } as usize;
        Some(Self {
            version,
            layer,
            has_crc: (word >> 16) & 1 == 0,
            bitrate,
            sample_rate,
            sample_rate_index,
            mode,
            mode_extension: ((word >> 4) & 3) as u8,
            frame_len,
        })
    }

    #[inline]
    pub(crate) fn is_mpeg1(&self) -> bool {
        self.version == MpegVersion::Mpeg1
    }

    #[inline]
    pub(crate) fn channels(&self) -> usize {
        if self.mode == ChannelMode::Mono { 1 } else { 2 }
    }

    /// Nombre de granules de 576 échantillons d'une trame de couche III.
    #[inline]
    pub(crate) fn granules(&self) -> usize {
        if self.is_mpeg1() { 2 } else { 1 }
    }

    /// Échantillons par canal produits par la trame.
    #[inline]
    pub(crate) fn samples(&self) -> usize {
        match self.layer {
            1 => 384,
            2 => 1152,
            _ => 576 * self.granules(),
        }
    }

    /// En-tête et CRC éventuel.
    #[inline]
    pub(crate) fn header_len(&self) -> usize {
        HEADER_LEN + if self.has_crc { 2 } else { 0 }
    }

    /// Longueur de l'information annexe (side info) de la couche III.
    #[inline]
    pub(crate) fn side_info_len(&self) -> usize {
        match (self.is_mpeg1(), self.mode == ChannelMode::Mono) {
            (true, true) => 17,
            (true, false) => 32,
            (false, true) => 9,
            (false, false) => 17,
        }
    }

    /// Même flux : version, layer, fréquence et nombre de canaux identiques.
    pub(crate) fn is_similar(&self, other: &Self) -> bool {
        self.version == other.version
            && self.layer == other.layer
            && self.sample_rate == other.sample_rate
            && self.channels() == other.channels()
    }
}

#[cfg(test)]
#[path = "mpeg_audio_header_tests.rs"]
mod tests;
