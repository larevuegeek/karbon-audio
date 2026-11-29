pub(crate) mod ebml;
mod matroska_detector;
mod matroska_reader;
mod matroska_track;
pub(crate) use matroska_detector::{EBML_MAGIC, detect_matroska_format, read_matroska_codec};
pub(crate) use matroska_reader::MatroskaReader;
pub(crate) use matroska_track::MatroskaCodec;

#[cfg(test)]
pub(crate) mod matroska_test_file;
