//! Formats de fichiers : signatures, extensions et lecture des conteneurs.

pub(crate) mod aiff;
pub(crate) mod amr;
pub(crate) mod ape;
pub(crate) mod asf;
pub(crate) mod au;
pub(crate) mod caf;
mod audio_format_detector;
mod audio_format_extension;
pub(crate) mod dff;
pub(crate) mod dsf;
pub(crate) mod flac;
pub(crate) mod matroska;
pub(crate) mod mpeg4;
pub(crate) mod mpeg_audio;
pub(crate) mod musepack;
pub(crate) mod ogg;
pub(crate) mod raw_aac;
pub(crate) mod sacd;
pub(crate) mod tta;
pub(crate) mod w64;
pub(crate) mod wave;
pub(crate) mod wavpack;
pub use audio_format_detector::detect_audio_format;
pub use audio_format_extension::expect_audio_format;

#[derive(Debug, PartialEq, Eq)]
pub enum AudioFormatResult {
    Detected(AudioFileFormat),
    Candidate(AudioFileFormat),
    NeedMoreData { minimum_len: usize },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AudioFileFormat {
    Flac,
    MpegAudio,
    Wave,
    /// Sony Wave64 : WAVE à GUID et tailles 64 bits.
    W64,
    Aiff,
    /// Sun/NeXT AU.
    Au,
    /// Apple Core Audio Format.
    Caf,
    /// Matroska et WebM (EBML).
    Matroska,
    Mpeg4,
    Ogg,
    Asf,
    Dsf,
    Dff,
    Ape,
    /// WavPack (.wv) : PCM entier ou flottant, sans perte ou hybride, et DSD.
    WavPack,
    /// True Audio (.tta).
    Tta,
    /// AMR au format de stockage (.amr, .awb), bande étroite ou large.
    Amr,
    /// Musepack SV7 et SV8 (.mpc).
    Musepack,
    /// Image disque SACD (.iso) : DST ou DSD brut.
    SacdIso,
    Dts,
    Ac3,
    /// E-AC-3 (Dolby Digital Plus) brut.
    Eac3,
    /// AAC sans conteneur : ADTS ou ADIF.
    RawAac,
    /// Trames FLAC sans signature `fLaC` ni métadonnées.
    RawFlac,
    Unknown,
}

impl AudioFileFormat {
    pub fn initial_probe_len(&self) -> usize {
        match self {
            Self::Flac | Self::Ogg | Self::Dsf | Self::MpegAudio => 4,

            Self::Wave | Self::Aiff => 12,
            Self::Ac3 | Self::Eac3 => 8,

            Self::Dff | Self::Ape | Self::Dts | Self::Asf | Self::Mpeg4 | Self::RawAac | Self::RawFlac => 16,
            Self::W64 | Self::Au | Self::Caf | Self::Matroska | Self::WavPack | Self::Tta | Self::Musepack | Self::SacdIso | Self::Amr => 16,

            Self::Unknown => 4,
        }
    }
}
