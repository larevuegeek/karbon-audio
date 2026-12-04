mod wave_format_detector;
pub(crate) use wave_format_detector::detect_wave_format;
mod wave_codec_detector;
pub(crate) use wave_codec_detector::{read_fmt_codec, read_wave_codec};
mod wave_reader;
pub(crate) use wave_reader::{read_fmt_encoding, read_wave_chunks, read_wave_layout};
