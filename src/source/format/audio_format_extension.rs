use super::AudioFileFormat;
use std::path::Path;

pub fn expect_audio_format(path: &str) -> AudioFileFormat {
    let Some(extension) = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
    else {
        return AudioFileFormat::Unknown;
    };

    if extension.eq_ignore_ascii_case("flac") {
        return AudioFileFormat::Flac;
    }

    if extension.eq_ignore_ascii_case("mp1")
        || extension.eq_ignore_ascii_case("mp2")
        || extension.eq_ignore_ascii_case("mp3")
        || extension.eq_ignore_ascii_case("mpa")
    {
        return AudioFileFormat::MpegAudio;
    }

    if extension.eq_ignore_ascii_case("wav") || extension.eq_ignore_ascii_case("wave") {
        return AudioFileFormat::Wave;
    }

    if extension.eq_ignore_ascii_case("w64") {
        return AudioFileFormat::W64;
    }

    if ["mka", "mkv", "webm", "weba"].iter().any(|known| extension.eq_ignore_ascii_case(known)) {
        return AudioFileFormat::Matroska;
    }

    if extension.eq_ignore_ascii_case("caf") {
        return AudioFileFormat::Caf;
    }

    if extension.eq_ignore_ascii_case("au") || extension.eq_ignore_ascii_case("snd") {
        return AudioFileFormat::Au;
    }

    if extension.eq_ignore_ascii_case("aif")
        || extension.eq_ignore_ascii_case("aiff")
        || extension.eq_ignore_ascii_case("aifc")
    {
        return AudioFileFormat::Aiff;
    }

    if extension.eq_ignore_ascii_case("m4a")
        || extension.eq_ignore_ascii_case("m4b")
        || extension.eq_ignore_ascii_case("mp4")
    {
        return AudioFileFormat::Mpeg4;
    }

    if extension.eq_ignore_ascii_case("ogg")
        || extension.eq_ignore_ascii_case("oga")
        || extension.eq_ignore_ascii_case("opus")
        || extension.eq_ignore_ascii_case("spx")
    {
        return AudioFileFormat::Ogg;
    }

    if extension.eq_ignore_ascii_case("asf") || extension.eq_ignore_ascii_case("wma") {
        return AudioFileFormat::Asf;
    }

    if extension.eq_ignore_ascii_case("dsf") {
        return AudioFileFormat::Dsf;
    }

    if extension.eq_ignore_ascii_case("dff") {
        return AudioFileFormat::Dff;
    }

    if extension.eq_ignore_ascii_case("ape") || extension.eq_ignore_ascii_case("mac") {
        return AudioFileFormat::Ape;
    }
    if extension.eq_ignore_ascii_case("wv") {
        return AudioFileFormat::WavPack;
    }
    if extension.eq_ignore_ascii_case("tta") {
        return AudioFileFormat::Tta;
    }
    if extension.eq_ignore_ascii_case("amr") || extension.eq_ignore_ascii_case("awb") {
        return AudioFileFormat::Amr;
    }
    if ["mpc", "mp+", "mpp"].iter().any(|known| extension.eq_ignore_ascii_case(known)) {
        return AudioFileFormat::Musepack;
    }
    if extension.eq_ignore_ascii_case("iso") {
        return AudioFileFormat::SacdIso;
    }
    if extension.eq_ignore_ascii_case("dts") {
        return AudioFileFormat::Dts;
    }
    if extension.eq_ignore_ascii_case("ac3") {
        return AudioFileFormat::Ac3;
    }
    if extension.eq_ignore_ascii_case("eac3") || extension.eq_ignore_ascii_case("ec3") {
        return AudioFileFormat::Eac3;
    }

    AudioFileFormat::Unknown
}
