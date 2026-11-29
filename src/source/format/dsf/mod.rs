mod dsf_format_detector;
pub(crate) use dsf_format_detector::detect_dsf_format;
mod dsf_codec_detector;
pub(crate) use dsf_codec_detector::read_dsf_codec;
mod dsf_reader;
pub(crate) use dsf_reader::read_dsf_layout;
