/// Paramètres du flux audio annoncés par le conteneur (WAVEFORMATEX de l'en-tête ASF).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmaStream {
    /// `wFormatTag` : 0x0160 (v1), 0x0161 (v2), 0x0162 (Pro), 0x0163 (Lossless), 0x000A (Voice).
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bytes_per_second: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
    /// Octets propres au codec, après le WAVEFORMATEX.
    pub extra: Vec<u8>,
}
