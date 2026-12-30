//! Type MIME et libellé court d'un fichier audio, d'après son format et son codec : en-tête
//! `Content-Type` d'une réponse HTTP, colonne « format » d'une bibliothèque.

use super::codec::AudioCodec;
use super::format::AudioFileFormat;

/// Type MIME du fichier : celui du conteneur, précisé par le codec quand le conteneur
/// n'en a pas d'officiel (`audio/amr-wb`, `audio/mpeg`).
pub fn mime_type(format: AudioFileFormat, codec: AudioCodec) -> &'static str {
    match format {
        AudioFileFormat::Flac | AudioFileFormat::RawFlac => "audio/flac",
        AudioFileFormat::MpegAudio => "audio/mpeg",
        AudioFileFormat::Wave => "audio/wav",
        AudioFileFormat::W64 => "audio/x-w64",
        AudioFileFormat::Aiff => "audio/aiff",
        AudioFileFormat::Au => "audio/basic",
        AudioFileFormat::Caf => "audio/x-caf",
        AudioFileFormat::Matroska => "audio/x-matroska",
        AudioFileFormat::Mpeg4 => "audio/mp4",
        AudioFileFormat::Ogg => "audio/ogg",
        AudioFileFormat::Asf => "audio/x-ms-wma",
        AudioFileFormat::Dsf => "audio/x-dsf",
        AudioFileFormat::Dff => "audio/x-dff",
        AudioFileFormat::Ape => "audio/x-ape",
        AudioFileFormat::WavPack => "audio/x-wavpack",
        AudioFileFormat::Tta => "audio/x-tta",
        AudioFileFormat::Amr if codec == AudioCodec::AmrWb => "audio/amr-wb",
        AudioFileFormat::Amr => "audio/amr",
        AudioFileFormat::Musepack => "audio/x-musepack",
        AudioFileFormat::SacdIso => "application/x-iso9660-image",
        AudioFileFormat::Dts => "audio/vnd.dts",
        AudioFileFormat::Ac3 => "audio/ac3",
        AudioFileFormat::Eac3 => "audio/eac3",
        AudioFileFormat::RawAac => "audio/aac",
        AudioFileFormat::Unknown => "application/octet-stream",
    }
}

/// Libellé court pour l'affichage : le codec pour les conteneurs qui en portent plusieurs
/// (`AAC` ou `ALAC` en MP4, `Opus` en Ogg), le format sinon (`FLAC`, `DSF`, `SACD`).
pub fn format_label(format: AudioFileFormat, codec: AudioCodec) -> &'static str {
    match format {
        AudioFileFormat::Mpeg4 | AudioFileFormat::Matroska | AudioFileFormat::Ogg | AudioFileFormat::Caf | AudioFileFormat::Asf
        | AudioFileFormat::MpegAudio
            if codec != AudioCodec::Unknown =>
        {
            codec_label(codec)
        }
        AudioFileFormat::Flac | AudioFileFormat::RawFlac => "FLAC",
        AudioFileFormat::MpegAudio => "MPEG",
        AudioFileFormat::Wave => "WAV",
        AudioFileFormat::W64 => "W64",
        AudioFileFormat::Aiff => "AIFF",
        AudioFileFormat::Au => "AU",
        AudioFileFormat::Caf => "CAF",
        AudioFileFormat::Matroska => "MKA",
        AudioFileFormat::Mpeg4 => "MP4",
        AudioFileFormat::Ogg => "Ogg",
        AudioFileFormat::Asf => "WMA",
        AudioFileFormat::Dsf => "DSF",
        AudioFileFormat::Dff => "DFF",
        AudioFileFormat::Ape => "APE",
        AudioFileFormat::WavPack => "WavPack",
        AudioFileFormat::Tta => "TTA",
        AudioFileFormat::Amr => codec_label(codec),
        AudioFileFormat::Musepack => "Musepack",
        AudioFileFormat::SacdIso => "SACD",
        AudioFileFormat::Dts => "DTS",
        AudioFileFormat::Ac3 => "AC-3",
        AudioFileFormat::Eac3 => "E-AC-3",
        AudioFileFormat::RawAac => "AAC",
        AudioFileFormat::Unknown => "?",
    }
}

fn codec_label(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Flac => "FLAC",
        AudioCodec::Mp1 => "MP1",
        AudioCodec::Mp2 => "MP2",
        AudioCodec::Mp3 => "MP3",
        AudioCodec::Aac => "AAC",
        AudioCodec::Alac => "ALAC",
        AudioCodec::Pcm => "PCM",
        AudioCodec::G711Alaw => "A-law",
        AudioCodec::G711Mulaw => "µ-law",
        AudioCodec::Adpcm => "ADPCM",
        AudioCodec::Vorbis => "Vorbis",
        AudioCodec::Opus => "Opus",
        AudioCodec::Speex => "Speex",
        AudioCodec::AmrNb => "AMR",
        AudioCodec::AmrWb => "AMR-WB",
        AudioCodec::Wma => "WMA",
        AudioCodec::Dsd => "DSD",
        AudioCodec::Dst => "DST",
        AudioCodec::Ape => "APE",
        AudioCodec::WavPack => "WavPack",
        AudioCodec::Tta => "TTA",
        AudioCodec::Musepack => "Musepack",
        AudioCodec::Dts => "DTS",
        AudioCodec::Ac3 => "AC-3",
        AudioCodec::Eac3 => "E-AC-3",
        AudioCodec::TrueHd => "TrueHD",
        AudioCodec::Mlp => "MLP",
        AudioCodec::Unknown => "?",
    }
}
