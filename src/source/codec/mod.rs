//! En-têtes et identification des codecs ; aucun décodage des échantillons.

pub(crate) mod ac3;
pub(crate) mod alac;
mod audio_codec_detector;
pub(crate) mod dsd;
pub(crate) mod dts;
pub(crate) mod flac;
pub(crate) mod mpeg_audio;
pub(crate) mod opus;
pub(crate) mod pcm;
pub(crate) mod speex;
pub(crate) mod vorbis;
pub use audio_codec_detector::detect_audio_codec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AudioCodec {
    Flac,
    Mp1,
    Mp2,
    Mp3,
    Aac,
    Alac,
    Pcm,
    /// G.711 loi A (téléphonie, 8 bits compandés).
    G711Alaw,
    /// G.711 loi µ.
    G711Mulaw,
    /// ADPCM du WAV (Microsoft, IMA) : 4 bits par échantillon.
    Adpcm,
    Vorbis,
    Opus,
    Speex,
    /// AMR bande étroite (8 kHz).
    AmrNb,
    /// AMR large bande (16 kHz, G.722.2).
    AmrWb,
    Wma,
    Dsd,
    Dst,
    Ape,
    WavPack,
    /// True Audio.
    Tta,
    Musepack,
    Dts,
    Ac3,
    Eac3,
    /// Dolby TrueHD, avec ou sans objets Atmos (ignorés).
    TrueHd,
    /// Meridian Lossless Packing (DVD-Audio), dont TrueHD est issu.
    Mlp,
    Unknown,
}
