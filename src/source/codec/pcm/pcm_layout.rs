//! Description d'un flux PCM non compressé : codage des échantillons et zone des données.
//! Remplie par les lecteurs WAVE et AIFF, consommée par le décodeur PCM.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PcmEncoding {
    /// Entier sur `bytes` octets (1 à 4). WAVE 8 bits est non signé (128 = silence).
    Int {
        bytes: u8,
        little_endian: bool,
        unsigned: bool,
    },
    /// Flottant IEEE sur 4 ou 8 octets.
    Float { bytes: u8, little_endian: bool },
    /// G.711 loi A : un octet, rendu en entier 16 bits.
    Alaw,
    /// G.711 loi µ : un octet, rendu en entier 16 bits.
    Mulaw,
}

impl PcmEncoding {
    pub(crate) fn bytes(self) -> u8 {
        match self {
            Self::Int { bytes, .. } | Self::Float { bytes, .. } => bytes,
            Self::Alaw | Self::Mulaw => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PcmLayout {
    pub sample_rate: u32,
    pub channels: u16,
    pub encoding: PcmEncoding,
    /// Position du premier échantillon dans le fichier.
    pub data_offset: u64,
    /// Octets d'échantillons utilisables, ramenés à un nombre entier de trames.
    pub data_len: u64,
}

impl PcmLayout {
    pub(crate) fn frame_len(&self) -> u64 {
        u64::from(self.channels) * u64::from(self.encoding.bytes())
    }

    pub(crate) fn total_frames(&self) -> u64 {
        self.data_len / self.frame_len()
    }
}
