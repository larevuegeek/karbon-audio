mod aiff_format_detector;
pub(crate) use aiff_format_detector::detect_aiff_format;
mod aiff_codec_detector;
pub(crate) use aiff_codec_detector::read_aiff_codec;
mod aiff_reader;
pub(crate) use aiff_reader::read_aiff_layout;
#[cfg(test)]
pub(crate) use aiff_reader::extended_to_u32;
