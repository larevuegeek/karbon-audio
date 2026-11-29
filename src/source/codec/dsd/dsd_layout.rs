//! Description d'un flux DSD brut : organisation des octets dans le fichier.
//! DSF range les canaux par blocs de 4096 octets ; DFF entrelace un octet par canal.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DsdInterleave {
    /// DSF : blocs de `block_size` octets par canal, à la suite ; bits LSB-first si `lsb_first`.
    Blocks { block_size: u32, lsb_first: bool },
    /// DFF : un octet par canal à tour de rôle, bits MSB-first.
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DsdLayout {
    /// Fréquence en bits par seconde et par canal : 2 822 400 pour DSD64.
    pub sample_rate: u32,
    pub channels: u16,
    pub interleave: DsdInterleave,
    pub data_offset: u64,
    /// Octets de données disponibles dans le fichier (blocs complets pour DSF).
    pub data_len: u64,
    /// Échantillons (bits) par canal réellement significatifs.
    pub total_bits: u64,
}
