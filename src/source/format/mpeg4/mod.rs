mod mpeg4_format_detector;
pub(crate) use mpeg4_format_detector::detect_mpeg4_format;
mod mpeg4_codec_detector;
pub(crate) use mpeg4_codec_detector::read_mpeg4_codec;
mod mpeg4_box;
mod mpeg4_reader;
mod mpeg4_sample_table;
mod mpeg4_track;
#[cfg(test)]
pub(crate) mod mpeg4_test_file;
pub(crate) use mpeg4_reader::Mpeg4Reader;
pub(crate) use mpeg4_sample_table::SampleTable;
pub(crate) use mpeg4_track::{Mpeg4Codec, Mpeg4Smpb, Mpeg4Track, read_esds};
#[cfg(test)]
pub(crate) use mpeg4_track::Mpeg4Edit;

#[cfg(test)]
#[path = "mpeg4_reader_tests.rs"]
mod tests;
