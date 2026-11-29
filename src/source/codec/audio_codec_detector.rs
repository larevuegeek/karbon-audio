use super::{AudioCodec, mpeg_audio};
use crate::source::format::{AudioFileFormat, AudioFormatResult, au, detect_audio_format};

// Le tampon doit commencer à l'en-tête audio, après les éventuels tags.
// MPEG-4 et WAVE demandent un parcours de boxes/chunks par le lecteur de fichier.
pub fn detect_audio_codec(header: &[u8]) -> AudioCodec {
    match detect_audio_format(header) {
        AudioFormatResult::Detected(AudioFileFormat::Flac) => AudioCodec::Flac,
        AudioFormatResult::Detected(AudioFileFormat::Ape)
        | AudioFormatResult::Candidate(AudioFileFormat::Ape) => AudioCodec::Ape,
        AudioFormatResult::Detected(AudioFileFormat::Dts) => AudioCodec::Dts,
        AudioFormatResult::Detected(AudioFileFormat::WavPack) => AudioCodec::WavPack,
        AudioFormatResult::Detected(AudioFileFormat::Tta) => AudioCodec::Tta,
        AudioFormatResult::Detected(AudioFileFormat::Amr) => crate::source::format::amr::amr_codec(header),
        AudioFormatResult::Detected(AudioFileFormat::Musepack)
        | AudioFormatResult::Candidate(AudioFileFormat::Musepack) => AudioCodec::Musepack,
        AudioFormatResult::Detected(AudioFileFormat::Au) => au::au_codec(header),
        AudioFormatResult::Candidate(AudioFileFormat::Ac3) => AudioCodec::Ac3,
        AudioFormatResult::Detected(AudioFileFormat::RawAac)
        | AudioFormatResult::Candidate(AudioFileFormat::RawAac) => AudioCodec::Aac,
        AudioFormatResult::Candidate(AudioFileFormat::MpegAudio) => {
            mpeg_audio::detect_mpeg_codec(header)
        }
        _ => AudioCodec::Unknown,
    }
}
